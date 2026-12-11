using System.Collections.Concurrent;
using System.Data.Common;
using System.Diagnostics;
using System.Runtime.CompilerServices;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Wire;
using Crossdock.Eventing;
using Crossdock.Eventing.Outbox;
using Crossdock.Infrastructure.ChangeLog;
using Microsoft.Data.Sqlite;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Diagnostics;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>The SQLite journal mode every database file of a fixture starts in. synchronous stays at the build default, FULL, as in the app.</summary>
public enum OutboxJournal
{
    /// <summary>The app's mode today: nothing sets a journal mode, so SQLite's default rollback journal (DELETE) is used.</summary>
    Delete,

    /// <summary>Write-ahead log.</summary>
    Wal,
}

/// <summary>The benchmark event (test data): one per order.</summary>
public sealed record OutboxBenchOrderPlaced([property: WireField(1)] Guid AggregateId, [property: WireField(2)] string Sku, [property: WireField(3)] int Quantity) : IEvent
{
    public static string WireName => "bench.order-placed";

    public static ushort WireVersion => 1;

    public static string AggregateType => "bench-order";
}

internal sealed class OutboxBenchOrder
{
    public Guid Id { get; set; }

    public string Sku { get; set; } = "";

    public int Quantity { get; set; }
}

internal sealed class OutboxBenchProducerDb(DbContextOptions<OutboxBenchProducerDb> options) : ChangeLoggedDbContext(options)
{
    public const string Prefix = "bprod_";

    public override string TablePrefix => Prefix;

    public DbSet<OutboxBenchOrder> Orders => Set<OutboxBenchOrder>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);
        modelBuilder.Entity<OutboxBenchOrder>(b =>
        {
            b.ToTable(Prefix + "orders");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).ValueGeneratedNever();
        });
        modelBuilder.ApplyOutbox(Prefix);
        modelBuilder.OutboxEvent<OutboxBenchOrderPlaced>();
    }
}

internal sealed class OutboxBenchConsumerDb(DbContextOptions<OutboxBenchConsumerDb> options) : ChangeLoggedDbContext(options)
{
    public const string Prefix = "bcons_";

    public override string TablePrefix => Prefix;

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);
        modelBuilder.ApplyInbox(Prefix);
    }
}

/// <summary>
/// Timestamps (Stopwatch ticks) of each event of a run, by order id: write started, producer commit returned, the dispatcher
/// about to publish, published by the dispatcher, handler body ran, handled (after the inbox commit and the ack); and the
/// begin and commit times of the producer's and the handler's transactions (<see cref="TxStamps"/>). A write that failed is
/// counted in <see cref="Failures"/> and no longer expected. Ids not registered are ignored.
/// </summary>
internal sealed class OutboxRecorder
{
    private ConcurrentDictionary<Guid, int> _index = new();
    private int _done;
    private int _expected;
    private int _failures;
    private TaskCompletionSource _all = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private volatile TaskCompletionSource? _skip;

    public Guid[] Ids { get; private set; } = [];

    public long[] Start { get; private set; } = [];

    public long[] Committed { get; private set; } = [];

    public long[] BeforePublish { get; private set; } = [];

    public long[] Published { get; private set; } = [];

    public long[] Body { get; private set; } = [];

    public long[] Handled { get; private set; } = [];

    /// <summary>The producer's transaction of each write (null when the write failed).</summary>
    public TxStamps?[] WriteTx { get; private set; } = [];

    /// <summary>The handler runner's transaction of each event.</summary>
    public TxStamps?[] HandleTx { get; private set; } = [];

    public bool[] Failed { get; private set; } = [];

    /// <summary>Writes that threw (their transaction rolled back, so their event does not exist).</summary>
    public int Failures => Volatile.Read(ref _failures);

    public Task AllHandled => _all.Task;

    public void Reset(int count)
    {
        var ids = new Guid[count];
        var index = new ConcurrentDictionary<Guid, int>();
        for (var i = 0; i < count; i++)
        {
            ids[i] = Guid.CreateVersion7();
            index[ids[i]] = i;
        }

        Start = new long[count];
        Committed = new long[count];
        BeforePublish = new long[count];
        Published = new long[count];
        Body = new long[count];
        Handled = new long[count];
        WriteTx = new TxStamps?[count];
        HandleTx = new TxStamps?[count];
        Failed = new bool[count];
        _done = 0;
        _failures = 0;
        _expected = count;
        _all = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        Ids = ids;
        _index = index;
        if (count == 0)
            _all.TrySetResult();
    }

    public void Mark(long[] times, Guid id)
    {
        var now = Stopwatch.GetTimestamp();
        if (_index.TryGetValue(id, out var i))
            Interlocked.CompareExchange(ref times[i], now, 0);
    }

    public void MarkWrite(Guid id, TxStamps tx)
    {
        var now = Stopwatch.GetTimestamp();
        if (_index.TryGetValue(id, out var i))
        {
            Interlocked.CompareExchange(ref Committed[i], now, 0);
            WriteTx[i] = tx;
        }
    }

    public void MarkBody(Guid id, TxStamps tx)
    {
        var now = Stopwatch.GetTimestamp();
        if (_index.TryGetValue(id, out var i) && Interlocked.CompareExchange(ref Body[i], now, 0) == 0)
            HandleTx[i] = tx;
    }

    public void MarkHandled(Guid id)
    {
        var now = Stopwatch.GetTimestamp();
        if (_index.TryGetValue(id, out var i) && !Volatile.Read(ref Failed[i]) && Interlocked.CompareExchange(ref Handled[i], now, 0) == 0)
            Done();
    }

    /// <summary>The write of event <paramref name="i"/> threw: it is counted and no longer waited for.</summary>
    public void Fail(int i)
    {
        Volatile.Write(ref Failed[i], true);
        Interlocked.Increment(ref _failures);
        Done();
    }

    private void Done()
    {
        if (Interlocked.Increment(ref _done) == _expected)
            _all.TrySetResult();
    }

    /// <summary>Arms the signal of the next skipped duplicate.</summary>
    public Task ExpectSkip()
    {
        var skip = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        _skip = skip;
        return skip.Task;
    }

    public void Skipped() => _skip?.TrySetResult();
}

/// <summary>Begin and commit times (Stopwatch ticks) of the last transaction of one DbContext instance.</summary>
internal sealed class TxStamps
{
    public long BeginStart;
    public long BeginDone;
    public long CommitStart;
    public long CommitDone;
}

/// <summary>
/// Times every EF transaction of the benchmark's module contexts (benchmark instrumentation, not product code): when BEGIN was
/// sent and returned (the wait for SQLite's write lock is inside it, as BeginTransaction sends BEGIN IMMEDIATE), and when
/// COMMIT was sent and returned. Producer transactions that are not the benchmark's own writes are the dispatcher's deletes:
/// they are queued in <see cref="DispatcherDeletes"/>. Every SQL command's duration is recorded per role (write, dispatcher,
/// handler) in <see cref="Commands"/>: a command that found the file busy waits inside it (Microsoft.Data.Sqlite sleeps and
/// retries), so a long one shows that wait.
/// </summary>
internal sealed class StageInterceptor : DbTransactionInterceptor, IDbCommandInterceptor
{
    private readonly ConditionalWeakTable<DbContext, TxStamps> _stamps = [];
    private readonly ConditionalWeakTable<DbContext, object> _writers = [];

    public ConcurrentQueue<TxStamps> DispatcherDeletes { get; private set; } = new();

    /// <summary>SQL command durations (ms) by role.</summary>
    public ConcurrentDictionary<string, ConcurrentQueue<double>> Commands { get; private set; } = new();

    public void ResetRun()
    {
        DispatcherDeletes = new ConcurrentQueue<TxStamps>();
        Commands = new ConcurrentDictionary<string, ConcurrentQueue<double>>();
    }

    public DbDataReader ReaderExecuted(DbCommand command, CommandExecutedEventData eventData, DbDataReader result)
    {
        Command(eventData);
        return result;
    }

    public ValueTask<DbDataReader> ReaderExecutedAsync(DbCommand command, CommandExecutedEventData eventData, DbDataReader result, CancellationToken cancellationToken = default)
    {
        Command(eventData);
        return ValueTask.FromResult(result);
    }

    public int NonQueryExecuted(DbCommand command, CommandExecutedEventData eventData, int result)
    {
        Command(eventData);
        return result;
    }

    public ValueTask<int> NonQueryExecutedAsync(DbCommand command, CommandExecutedEventData eventData, int result, CancellationToken cancellationToken = default)
    {
        Command(eventData);
        return ValueTask.FromResult(result);
    }

    public object? ScalarExecuted(DbCommand command, CommandExecutedEventData eventData, object? result)
    {
        Command(eventData);
        return result;
    }

    public ValueTask<object?> ScalarExecutedAsync(DbCommand command, CommandExecutedEventData eventData, object? result, CancellationToken cancellationToken = default)
    {
        Command(eventData);
        return ValueTask.FromResult(result);
    }

    private void Command(CommandExecutedEventData eventData)
    {
        var role = eventData.Context switch
        {
            OutboxBenchProducerDb p when _writers.TryGetValue(p, out _) => "write",
            OutboxBenchProducerDb => "dispatcher",
            OutboxBenchConsumerDb => "handler",
            _ => null,
        };
        if (role is not null)
            Commands.GetOrAdd(role, _ => new ConcurrentQueue<double>()).Enqueue(eventData.Duration.TotalMilliseconds);
    }

    public TxStamps Of(DbContext context) => _stamps.GetValue(context, _ => new TxStamps());

    /// <summary>Marks <paramref name="context"/> as a benchmark write, not the dispatcher.</summary>
    public void Writer(DbContext context) => _writers.AddOrUpdate(context, this);

    public override InterceptionResult<DbTransaction> TransactionStarting(DbConnection connection, TransactionStartingEventData eventData, InterceptionResult<DbTransaction> result)
    {
        Begin(eventData.Context);
        return result;
    }

    public override ValueTask<InterceptionResult<DbTransaction>> TransactionStartingAsync(DbConnection connection, TransactionStartingEventData eventData, InterceptionResult<DbTransaction> result, CancellationToken cancellationToken = default)
    {
        Begin(eventData.Context);
        return ValueTask.FromResult(result);
    }

    public override DbTransaction TransactionStarted(DbConnection connection, TransactionEndEventData eventData, DbTransaction result)
    {
        Started(eventData.Context);
        return result;
    }

    public override ValueTask<DbTransaction> TransactionStartedAsync(DbConnection connection, TransactionEndEventData eventData, DbTransaction result, CancellationToken cancellationToken = default)
    {
        Started(eventData.Context);
        return ValueTask.FromResult(result);
    }

    public override InterceptionResult TransactionCommitting(DbTransaction transaction, TransactionEventData eventData, InterceptionResult result)
    {
        Committing(eventData.Context);
        return result;
    }

    public override ValueTask<InterceptionResult> TransactionCommittingAsync(DbTransaction transaction, TransactionEventData eventData, InterceptionResult result, CancellationToken cancellationToken = default)
    {
        Committing(eventData.Context);
        return ValueTask.FromResult(result);
    }

    public override void TransactionCommitted(DbTransaction transaction, TransactionEndEventData eventData) => Committed(eventData.Context);

    public override Task TransactionCommittedAsync(DbTransaction transaction, TransactionEndEventData eventData, CancellationToken cancellationToken = default)
    {
        Committed(eventData.Context);
        return Task.CompletedTask;
    }

    private void Begin(DbContext? context)
    {
        if (context is not null)
        {
            var stamps = new TxStamps { BeginStart = Stopwatch.GetTimestamp() };
            _stamps.AddOrUpdate(context, stamps);
        }
    }

    private void Started(DbContext? context)
    {
        if (context is not null && _stamps.TryGetValue(context, out var stamps))
            stamps.BeginDone = Stopwatch.GetTimestamp();
    }

    private void Committing(DbContext? context)
    {
        if (context is not null && _stamps.TryGetValue(context, out var stamps))
            stamps.CommitStart = Stopwatch.GetTimestamp();
    }

    private void Committed(DbContext? context)
    {
        if (context is null || !_stamps.TryGetValue(context, out var stamps))
            return;
        stamps.CommitDone = Stopwatch.GetTimestamp();
        if (context is OutboxBenchProducerDb && !_writers.TryGetValue(context, out _))
            DispatcherDeletes.Enqueue(stamps);
    }
}

/// <summary>
/// Counts the host's warnings and errors (the dispatcher's failed passes, handler failures, a background service that
/// stopped the host), by category, level and exception, so a run reports them instead of hiding them.
/// </summary>
internal sealed class CountingLoggerProvider : ILoggerProvider
{
    private ConcurrentDictionary<string, int> _counts = new();

    public IReadOnlyDictionary<string, int> Snapshot() => new Dictionary<string, int>(_counts);

    public void Reset() => _counts = new ConcurrentDictionary<string, int>();

    public ILogger CreateLogger(string categoryName) => new Counter(this, categoryName);

    public void Dispose()
    {
    }

    private sealed class Counter(CountingLoggerProvider owner, string category) : ILogger
    {
        public IDisposable? BeginScope<TState>(TState state)
            where TState : notnull => null;

        public bool IsEnabled(LogLevel logLevel) => logLevel >= LogLevel.Warning;

        public void Log<TState>(LogLevel logLevel, EventId eventId, TState state, Exception? exception, Func<TState, Exception?, string> formatter)
        {
            if (!IsEnabled(logLevel))
                return;
            var shortCategory = category[(category.LastIndexOf('.') + 1)..];
            var inner = exception;
            while (inner?.InnerException is not null)
                inner = inner.InnerException;
            var key = $"{logLevel} {shortCategory}{(inner is null ? "" : $": {inner.GetType().Name}: {inner.Message}")}";
            owner._counts.AddOrUpdate(key, 1, (_, n) => n + 1);
        }
    }
}

/// <summary>The handler: no business effect, so its transaction holds only the inbox row (and its change log).</summary>
internal sealed class OutboxBenchHandler(OutboxRecorder recorder, OutboxBenchConsumerDb db, StageInterceptor stages) : IEventHandler<OutboxBenchOrderPlaced>
{
    public static string HandlerName => "record-order";

    public Task HandleAsync(OutboxBenchOrderPlaced @event, EventContext context, CancellationToken cancellationToken)
    {
        // The runner's DbContext (the same scoped instance): its transaction began before the body ran.
        recorder.MarkBody(@event.AggregateId, stages.Of(db));
        return Task.CompletedTask;
    }
}

/// <summary>BeforePublishAsync fires just before the dispatcher's publish; Published after the broker accepted the event; Handled after the inbox commit and the ack; DuplicateSkipped after a duplicate's commit and ack.</summary>
internal sealed class OutboxBenchProbe(OutboxRecorder recorder) : IEventingProbe
{
    public ConcurrentDictionary<Guid, OutgoingEvent> Events { get; } = new();

    Task IEventingProbe.BeforePublishAsync(string module, OutgoingEvent @event, CancellationToken cancellationToken)
    {
        recorder.Mark(recorder.BeforePublish, @event.AggregateId);
        return Task.CompletedTask;
    }

    void IEventingProbe.Published(string module, OutgoingEvent @event, EventPublished result)
    {
        Events[@event.AggregateId] = @event;
        recorder.Mark(recorder.Published, @event.AggregateId);
    }

    void IEventingProbe.Handled(string handler, EventDelivery delivery) => recorder.MarkHandled(delivery.AggregateId);

    void IEventingProbe.DuplicateSkipped(string handler, EventDelivery delivery) => recorder.Skipped();
}

internal sealed class OutboxBenchDatabaseCreator<TContext>(IServiceProvider services) : IHostedService
    where TContext : DbContext
{
    public async Task StartAsync(CancellationToken cancellationToken)
    {
        await using var scope = services.CreateAsyncScope();
        await scope.ServiceProvider.GetRequiredService<TContext>().Database.EnsureCreatedAsync(cancellationToken);
    }

    public Task StopAsync(CancellationToken cancellationToken) => Task.CompletedTask;
}

/// <summary>
/// MSG 9 as the app wires it: the Messaging module (broker, "Data Source=messaging.db"), a producing module with an outbox
/// and a consuming module with one inbox handler, each on its own SQLite file, in one host, all options at their defaults.
/// Connection strings are the app's form (pooling on). Every file starts in <see cref="OutboxJournal"/>.
/// </summary>
internal sealed class OutboxFixture : IAsyncDisposable
{
    public const string ProducerModule = "producer";
    public const string ConsumerModule = "consumer";

    private readonly IHost _host;
    private readonly TaskCompletionSource _stopping = new(TaskCreationOptions.RunContinuationsAsynchronously);

    private OutboxFixture(IHost host, string directory, OutboxRecorder recorder, OutboxBenchProbe probe, StageInterceptor stages, CountingLoggerProvider logs)
    {
        _host = host;
        Directory = directory;
        Recorder = recorder;
        Probe = probe;
        Stages = stages;
        Logs = logs;
        host.Services.GetRequiredService<IHostApplicationLifetime>().ApplicationStopping.Register(() => _stopping.TrySetResult());
    }

    public string Directory { get; }

    public OutboxRecorder Recorder { get; }

    public OutboxBenchProbe Probe { get; }

    public StageInterceptor Stages { get; }

    public CountingLoggerProvider Logs { get; }

    /// <summary>Completes when the host starts stopping by itself (a background service failed: the host's default StopHost).</summary>
    public Task HostStopping => _stopping.Task;

    public static string[] Files(string directory) =>
        [Path.Combine(directory, "messaging.db"), Path.Combine(directory, "producer.db"), Path.Combine(directory, "consumer.db")];

    public static async Task<OutboxFixture> StartAsync(OutboxJournal journal)
    {
        var directory = BenchmarkLogs.NewDirectory();
        System.IO.Directory.CreateDirectory(directory);
        var files = Files(directory);
        foreach (var file in files)
            SqliteJournal.Prepare(file, journal);
        var recorder = new OutboxRecorder();
        recorder.Reset(0);
        var probe = new OutboxBenchProbe(recorder);
        var stages = new StageInterceptor();
        var logs = new CountingLoggerProvider();
        var builder = Host.CreateApplicationBuilder(new HostApplicationBuilderSettings { ContentRootPath = directory });
        builder.Logging.ClearProviders();
        builder.Logging.AddProvider(logs);
        builder.Configuration.AddInMemoryCollection(new Dictionary<string, string?>
        {
            [$"ConnectionStrings:{MessagingModule.ConnectionStringName}"] = "Data Source=messaging.db",
        });
        builder.Services.AddMessagingModule(builder.Configuration);
        builder.Services.AddSingleton<IEventingProbe>(probe);
        builder.Services.AddSingleton(recorder);
        builder.Services.AddSingleton(stages);
        AddContext<OutboxBenchProducerDb>(builder.Services, files[1]);
        builder.Services.AddOutbox<OutboxBenchProducerDb>(ProducerModule);
        AddContext<OutboxBenchConsumerDb>(builder.Services, files[2]);
        builder.Services.AddEventHandler<OutboxBenchConsumerDb, OutboxBenchOrderPlaced, OutboxBenchHandler>(ConsumerModule, ProducerModule);
        var host = builder.Build();
        await host.StartAsync();
        var fixture = new OutboxFixture(host, directory, recorder, probe, stages, logs);
        await fixture.WaitForSubscriptionAsync();
        return fixture;
    }

    private static void AddContext<TContext>(IServiceCollection services, string path)
        where TContext : DbContext
    {
        services.AddDbContext<TContext>((sp, o) =>
            o.UseSqlite(new SqliteConnectionStringBuilder { DataSource = path }.ToString())
                .AddInterceptors(sp.GetRequiredService<ChangeLogInterceptor>(), sp.GetRequiredService<StageInterceptor>()));
        services.AddHostedService<OutboxBenchDatabaseCreator<TContext>>();
    }

    /// <summary>Writes one event and waits until it is handled, so the handler's queue is bound before a run starts.</summary>
    private async Task WaitForSubscriptionAsync()
    {
        Recorder.Reset(1);
        await WriteAsync(Recorder.Ids[0]);
        await Recorder.AllHandled.WaitAsync(TimeSpan.FromMinutes(1));
    }

    /// <summary>
    /// The order and its event in one SaveChanges, as a module's command writes them (no retry: an exception reaches the
    /// caller, as it would reach the app's caller); returns after the commit.
    /// </summary>
    public async Task WriteAsync(Guid orderId)
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("bench");
        var db = scope.ServiceProvider.GetRequiredService<OutboxBenchProducerDb>();
        Stages.Writer(db);
        db.Orders.Add(new OutboxBenchOrder { Id = orderId, Sku = "SKU-1", Quantity = 1 });
        await scope.ServiceProvider.GetRequiredService<OutboxWriter<OutboxBenchProducerDb>>().AddAsync(new OutboxBenchOrderPlaced(orderId, "SKU-1", 1));
        await db.SaveChangesAsync();
        Recorder.MarkWrite(orderId, Stages.Of(db));
    }

    /// <summary>SQLITE_BUSY (5) or SQLITE_LOCKED (6), thrown directly (BEGIN) or wrapped by EF (a statement in SaveChanges).</summary>
    public static bool IsLocked(Exception e) =>
        (e as SqliteException ?? e.InnerException as SqliteException) is { SqliteErrorCode: 5 or 6 };

    /// <summary>The same order row in a plain SaveChanges (change log included, no event).</summary>
    public async Task PlainWriteAsync(Guid orderId)
    {
        await using var scope = _host.Services.CreateAsyncScope();
        scope.ServiceProvider.GetRequiredService<ActorContext>().Set("bench");
        var db = scope.ServiceProvider.GetRequiredService<OutboxBenchProducerDb>();
        Stages.Writer(db);
        db.Orders.Add(new OutboxBenchOrder { Id = orderId, Sku = "SKU-1", Quantity = 1 });
        await db.SaveChangesAsync();
    }

    /// <summary>Publishes an already-handled event again (same message id) and waits until its handler skipped it.</summary>
    public async Task RedeliverAsync(Guid orderId)
    {
        var skipped = Recorder.ExpectSkip();
        var published = await _host.Services.GetRequiredService<IEventPublisher>().PublishAsync(Probe.Events[orderId]);
        if (published.IsFailure)
            throw new InvalidOperationException(published.Error.Message);
        await skipped.WaitAsync(TimeSpan.FromSeconds(30));
    }

    public async ValueTask DisposeAsync()
    {
        await _host.StopAsync();
        _host.Dispose();
        SqliteConnection.ClearAllPools();
        BenchmarkLogs.Delete(Directory);
    }
}

internal static class SqliteJournal
{
    /// <summary>Creates the file in the journal mode (WAL persists in the file; DELETE is SQLite's default).</summary>
    public static void Prepare(string path, OutboxJournal journal)
    {
        using var connection = new SqliteConnection(new SqliteConnectionStringBuilder { DataSource = path, Pooling = false }.ToString());
        connection.Open();
        var mode = Scalar(connection, journal == OutboxJournal.Wal ? "PRAGMA journal_mode=WAL;" : "PRAGMA journal_mode=DELETE;");
        if (!string.Equals(mode, journal.ToString(), StringComparison.OrdinalIgnoreCase))
            throw new InvalidOperationException($"{path}: journal_mode is {mode}, not {journal}.");
    }

    /// <summary>journal_mode and synchronous of a new connection to the file, as the app's connections see them.</summary>
    public static string Read(string path)
    {
        using var connection = new SqliteConnection(new SqliteConnectionStringBuilder { DataSource = path, Pooling = false }.ToString());
        connection.Open();
        return $"journal_mode={Scalar(connection, "PRAGMA journal_mode;")} synchronous={Scalar(connection, "PRAGMA synchronous;")}";
    }

    public static string Scalar(SqliteConnection connection, string sql)
    {
        using var command = connection.CreateCommand();
        command.CommandText = sql;
        return Convert.ToString(command.ExecuteScalar(), System.Globalization.CultureInfo.InvariantCulture) ?? "";
    }
}
