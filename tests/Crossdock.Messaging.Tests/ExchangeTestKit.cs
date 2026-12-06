using System.Text;
using Crossdock.Contracts;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests;

/// <summary>Shared helpers for exchange, queue and binding tests.</summary>
internal static class ExchangeTestKit
{
    public const string Actor = "test:user";

    public static async Task<ExchangeDefinition> DeclareExchangeAsync(
        this MessagingTestHost host, string name, ExchangeType type, string? alternate = null, int partitions = 1, LogConfig? config = null)
    {
        var result = await host.ExchangeAsync(c => c.HandleAsync(new DeclareExchange(name, type, alternate, partitions, config ?? TestConfigs.Small())));
        Assert.True(result.IsSuccess, result.IsFailure ? result.Error.Message : null);
        return result.Value;
    }

    public static async Task<QueueDefinition> DeclareQueueAsync(this MessagingTestHost host, string name, int partitions = 1, LogConfig? config = null)
    {
        var result = await host.ExchangeAsync(c => c.HandleAsync(new DeclareQueue(name, partitions, config ?? TestConfigs.Small())));
        Assert.True(result.IsSuccess, result.IsFailure ? result.Error.Message : null);
        return result.Value;
    }

    public static async Task<BindingInfo> BindQueueAsync(this MessagingTestHost host, string exchange, string queue, BindingRule rule)
    {
        var result = await host.ExchangeAsync(c => c.HandleAsync(new Bind(exchange, new BindingDestination.ToQueue(queue), rule)));
        Assert.True(result.IsSuccess, result.IsFailure ? result.Error.Message : null);
        return result.Value;
    }

    public static async Task<BindingInfo> BindExchangeAsync(this MessagingTestHost host, string source, string destination, BindingRule rule)
    {
        var result = await host.ExchangeAsync(c => c.HandleAsync(new Bind(source, new BindingDestination.ToExchange(destination), rule)));
        Assert.True(result.IsSuccess, result.IsFailure ? result.Error.Message : null);
        return result.Value;
    }

    public static BindingRule Key(string pattern) => new BindingRule.RoutingKey(pattern);

    public static BindingRule Headers(HeaderMatchMode mode, params (string Name, string Value)[] args) =>
        new BindingRule.Headers(mode, args.ToDictionary(a => a.Name, a => a.Value, StringComparer.Ordinal));

    /// <summary>Runs an exchange command in its own scope (like one request) with the test actor.</summary>
    public static async Task<T> ExchangeAsync<T>(this MessagingTestHost host, Func<ExchangeCommands, Task<T>> action)
    {
        await using var scope = host.Scope(Actor);
        return await action(scope.Get<ExchangeCommands>());
    }

    public static Task<Result<Routed, ExchangeError>> PublishAsync(
        this MessagingTestHost host, string exchange, string routingKey, string value, string? key = null, params (string Name, string Value)[] headers) =>
        host.ExchangeAsync(c => c.HandleAsync(new PublishToExchange(exchange, routingKey, Message(value, key, headers))));

    public static async Task<Routed> PublishOkAsync(
        this MessagingTestHost host, string exchange, string routingKey, string value, string? key = null, params (string Name, string Value)[] headers)
    {
        var result = await host.PublishAsync(exchange, routingKey, value, key, headers);
        Assert.True(result.IsSuccess, result.IsFailure ? result.Error.Message : null);
        return result.Value;
    }

    public static AppendRecord Message(string value, string? key = null, params (string Name, string Value)[] headers) => new(
        key is null ? null : Encoding.UTF8.GetBytes(key),
        Encoding.UTF8.GetBytes(value),
        Headers: headers.Select(h => new RecordHeader(h.Name, Encoding.UTF8.GetBytes(h.Value))).ToList());

    /// <summary>Every message in the queue, read from the start by a new reader (a replay), pointers resolved.</summary>
    public static async Task<List<QueueMessage>> ReadQueueAsync(this MessagingTestHost host, string queue)
    {
        var reader = await host.Get<ExchangeBroker>().OpenQueueReaderAsync(queue) ?? throw new InvalidOperationException($"No queue {queue}.");
        var messages = new List<QueueMessage>();
        while (reader.Poll() is { Count: > 0 } batch)
            messages.AddRange(batch);
        return messages;
    }

    /// <summary>The values of every message in the queue, in order.</summary>
    public static async Task<List<string>> ValuesAsync(this MessagingTestHost host, string queue) =>
        [.. (await host.ReadQueueAsync(queue)).Select(m => Encoding.UTF8.GetString(m.Message.Value!))];

    public static string Text(byte[]? bytes) => bytes is null ? "<null>" : Encoding.UTF8.GetString(bytes);
}
