using Crossdock.Messaging.Competitors.Harness;
using Microsoft.Data.Sqlite;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;
using Paramore.Brighter;
using Paramore.Brighter.Extensions.DependencyInjection;
using Paramore.Brighter.Inbox;
using Paramore.Brighter.Inbox.Attributes;
using Paramore.Brighter.Inbox.Sqlite;
using Paramore.Brighter.Observability;
using Paramore.Brighter.Outbox.Sqlite;
using Paramore.Brighter.ServiceActivator.Extensions.DependencyInjection;
using Paramore.Brighter.ServiceActivator.Extensions.Hosting;
using Paramore.Brighter.Sqlite;

namespace Crossdock.Messaging.Competitors.Products;

/// <summary>The event; its request id is the order id, so the inbox and the recorder key on the same value.</summary>
public sealed class BrOrderPlaced : Event
{
    public BrOrderPlaced()
        : base(Id.Random())
    {
    }

    public Guid OrderId { get; set; }

    public string Sku { get; set; } = "";

    public int Quantity { get; set; }
}

/// <summary>Outermost step of the handler pipeline: signals when the whole pipeline (inbox included) has finished.</summary>
[AttributeUsage(AttributeTargets.Method)]
public sealed class PipelineDoneAsyncAttribute(int step) : RequestHandlerAttribute(step, HandlerTiming.Before)
{
    public override Type GetHandlerType() => typeof(PipelineDoneHandlerAsync<>);
}

public sealed class PipelineDoneHandlerAsync<TRequest>(Recorder recorder) : RequestHandlerAsync<TRequest>
    where TRequest : class, IRequest
{
    public override async Task<TRequest> HandleAsync(TRequest command, CancellationToken cancellationToken = default)
    {
        var orderId = (command as BrOrderPlaced)?.OrderId ?? Guid.Empty;
        var handled = BrOrderPlacedHandler.HandledOnce(orderId);
        try
        {
            return await base.HandleAsync(command, cancellationToken);
        }
        finally
        {
            if (handled)
                recorder.Skipped(); // a delivery of an id the handler already ran for: the inbox step decided it
            else
                recorder.Done(orderId);
        }
    }
}

/// <summary>The handler: no business effect. The inbox step (once only) records the request in the SQLite inbox after it runs.</summary>
public sealed class BrOrderPlacedHandler(Recorder recorder) : RequestHandlerAsync<BrOrderPlaced>
{
    private static readonly System.Collections.Concurrent.ConcurrentDictionary<Guid, bool> s_handled = new();

    public static bool HandledOnce(Guid orderId) => s_handled.ContainsKey(orderId);

    public static void Clear() => s_handled.Clear();

    [PipelineDoneAsync(0)]
    [UseInboxAsync(1, typeof(BrOrderPlacedHandler), true, HandlerTiming.Before, OnceOnlyAction.Warn)]
    public override async Task<BrOrderPlaced> HandleAsync(BrOrderPlaced command, CancellationToken cancellationToken = default)
    {
        s_handled[command.OrderId] = true;
        recorder.Body(command.OrderId);
        return await base.HandleAsync(command, cancellationToken);
    }
}

/// <summary>
/// Brighter 10.8.2: the SQLite outbox (DepositPostAsync in the business transaction, then ClearOutboxAsync right after the
/// commit: the documented lowest-latency dispatch), the in-memory transport (InternalBus), a Proactor message pump from
/// the Service Activator, and the SQLite inbox (UseInboxAsync, once only). Business table and outbox share the producer
/// file; the inbox has the consumer file.
/// </summary>
internal sealed class BrighterProduct(string directory, Recorder recorder, TimeSpan? emptyChannelDelay = null) : IProduct
{
    private static readonly RoutingKey s_routingKey = new("bench.order-placed");
    private RelationalDatabaseConfiguration? _producer;
    private InternalBus? _bus;
    private IHost? _host;
    private readonly System.Collections.Concurrent.ConcurrentDictionary<Guid, Id> _messageOfOrder = new();

    public string Name => emptyChannelDelay is { } delay ? $"Brighter 10.8.2 (EmptyChannelDelay {delay.TotalMilliseconds} ms)" : "Brighter 10.8.2";

    public IReadOnlyList<string> DatabaseFiles { get; } = [Path.Combine(directory, "producer.db"), Path.Combine(directory, "consumer.db")];

    public string SkipScope => "enqueue the same message (read back from the outbox) on the InternalBus → pump → UseInboxAsync finds it → skip (outermost pipeline step returns)";

    public async Task StartAsync()
    {
        foreach (var file in DatabaseFiles)
            SqliteFiles.Prepare(file, Journal.Wal);
        BrOrderPlacedHandler.Clear();
        _producer = new RelationalDatabaseConfiguration(SqliteFiles.ConnectionString(DatabaseFiles[0]), outBoxTableName: "Outbox");
        var consumer = new RelationalDatabaseConfiguration(SqliteFiles.ConnectionString(DatabaseFiles[1]), inboxTableName: "Inbox");
        Execute(_producer.ConnectionString, "CREATE TABLE orders (Id TEXT NOT NULL PRIMARY KEY, Sku TEXT NOT NULL, Quantity INTEGER NOT NULL);");
        Execute(_producer.ConnectionString, SqliteOutboxBuilder.GetDDL("Outbox", hasBinaryMessagePayload: false));
        Execute(consumer.ConnectionString, SqliteInboxBuilder.GetDDL("Inbox", binary: false));

        _bus = new InternalBus();
        var builder = Host.CreateApplicationBuilder(new HostApplicationBuilderSettings { ContentRootPath = directory });
        builder.Logging.ClearProviders();
        builder.Services.AddSingleton(recorder);
        builder.Services.AddSingleton<IAmARelationalDatabaseConfiguration>(_producer);
        builder.Services.AddTransient(typeof(PipelineDoneHandlerAsync<>));
        builder.Services.AddConsumers(options =>
            {
                options.Subscriptions =
                [
                    new Subscription<BrOrderPlaced>(
                        new SubscriptionName("bench.order-placed.subscription"),
                        new ChannelName("bench.order-placed"),
                        s_routingKey,
                        messagePumpType: MessagePumpType.Proactor,
                        emptyChannelDelay: emptyChannelDelay),
                ];
                options.DefaultChannelFactory = new InMemoryChannelFactory(_bus, TimeProvider.System);
                options.InboxConfiguration = new InboxConfiguration(new SqliteInbox(consumer));
                options.HandlerLifetime = ServiceLifetime.Scoped;
            })
            .AddProducers(configure =>
            {
                configure.ProducerRegistry = new InMemoryProducerRegistryFactory(
                    _bus, [new Publication { Topic = s_routingKey, RequestType = typeof(BrOrderPlaced) }], InstrumentationOptions.None).Create();
                configure.Outbox = new SqliteOutbox(_producer);
                configure.ConnectionProvider = typeof(SqliteConnectionProvider);
                configure.TransactionProvider = typeof(SqliteTransactionProvider);
            })
            .AutoFromAssemblies([typeof(BrOrderPlaced).Assembly]);
        builder.Services.AddHostedService<ServiceActivatorHostedService>();
        _host = builder.Build();
        await _host.StartAsync();
    }

    private static void Execute(string connectionString, string sql)
    {
        using var connection = new SqliteConnection(connectionString);
        connection.Open();
        using var command = connection.CreateCommand();
        command.CommandText = sql;
        command.ExecuteNonQuery();
    }

    public async Task WriteAsync(Guid orderId)
    {
        var processor = _host!.Services.GetRequiredService<IAmACommandProcessor>();
        var transaction = new SqliteTransactionProvider(_producer!);
        Id id;
        try
        {
            var connection = await transaction.GetConnectionAsync();
            var tx = await transaction.GetTransactionAsync();
            await using (var command = connection.CreateCommand())
            {
                command.Transaction = tx;
                command.CommandText = "INSERT INTO orders (Id, Sku, Quantity) VALUES ($id, 'SKU-1', 1);";
                var parameter = command.CreateParameter();
                parameter.ParameterName = "$id";
                parameter.Value = orderId.ToString();
                command.Parameters.Add(parameter);
                await command.ExecuteNonQueryAsync();
            }

            id = await processor.DepositPostAsync(new BrOrderPlaced { OrderId = orderId, Sku = "SKU-1", Quantity = 1 }, transaction);
            await transaction.CommitAsync(CancellationToken.None);
        }
        catch
        {
            await transaction.RollbackAsync(CancellationToken.None);
            throw;
        }
        finally
        {
            transaction.Close();
        }

        recorder.Committed(orderId);
        _messageOfOrder[orderId] = id;
        await processor.ClearOutboxAsync([id]);
    }

    public async Task PlainWriteAsync(Guid orderId)
    {
        await using var connection = new SqliteConnection(_producer!.ConnectionString);
        await connection.OpenAsync();
        await using var tx = await connection.BeginTransactionAsync();
        await using (var command = connection.CreateCommand())
        {
            command.Transaction = (SqliteTransaction)tx;
            command.CommandText = "INSERT INTO orders (Id, Sku, Quantity) VALUES ($id, 'SKU-1', 1);";
            command.Parameters.AddWithValue("$id", orderId.ToString());
            await command.ExecuteNonQueryAsync();
        }

        await tx.CommitAsync();
    }

    public async Task RedeliverAsync(Guid orderId)
    {
        var outbox = new SqliteOutbox(_producer!);
        var message = await outbox.GetAsync(_messageOfOrder[orderId], new RequestContext());
        _bus!.Enqueue(message);
    }

    public async ValueTask DisposeAsync()
    {
        if (_host is null)
            return;
        await _host.StopAsync();
        _host.Dispose();
        SqliteConnection.ClearAllPools();
    }
}
