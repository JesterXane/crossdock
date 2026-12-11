using Crossdock.Kernel;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Wire;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.RequestReply;
using Crossdock.Messaging.Tests.Groups;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;

namespace Crossdock.Messaging.Tests.RequestReply;

/// <summary>A test request: the price of a SKU for a customer (test data, not real).</summary>
public sealed record PriceQuery(
    [property: WireField(1)] string Sku,
    [property: WireField(2)] int Quantity) : IRequest<PriceQuote>
{
    public static string WireName => "test.price-query";

    public static ushort WireVersion => 1;
}

/// <summary>The reply to a <see cref="PriceQuery"/>.</summary>
public sealed record PriceQuote(
    [property: WireField(1)] string Sku,
    [property: WireField(2)] decimal UnitPrice,
    [property: WireField(3)] string QuotedBy) : IWireMessage
{
    public static string WireName => "test.price-quote";

    public static ushort WireVersion => 1;
}

/// <summary>What the audit holds for one late reply: the row and its subtypes.</summary>
internal sealed record LateReplyView(LateReply Row, string? RepliedBy, LateReplyPosition? Position);

/// <summary>Shared helpers for the MSG 8 tests. One tick of the simulation clock is one minute.</summary>
internal static class RequestReplyTestKit
{
    /// <summary>The caller's actor in the tests (a test actor, not a real person).</summary>
    public const string Caller = "ops:test-caller";

    /// <summary>The responder's actor in the tests.</summary>
    public const string Responder = "svc:test-pricing";

    public static readonly DateTimeOffset Start = new(2026, 12, 7, 0, 0, 0, TimeSpan.Zero);

    public static readonly TimeSpan Tick = TimeSpan.FromMinutes(1);

    public static DateTimeOffset AtTick(int tick) => Start + (Tick * tick);

    public static RequestReplyBroker Rpc(this MessagingTestHost host) => host.Get<RequestReplyBroker>();

    public static Task<MessagingTestHost> StartAsync(FakeTimeProvider time, MessagingTestHost? reuse = null, Action<Microsoft.Extensions.DependencyInjection.IServiceCollection>? services = null) =>
        MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = time, Jitter = FixedJitter.Full, BackgroundServices = false, Reuse = reuse, Services = services });

    public static async Task<RequesterInstance> AttachAsync(this MessagingTestHost host, string instanceId)
    {
        var attached = await host.Rpc().AttachAsync(instanceId);
        Assert.True(attached.IsSuccess, attached.IsFailure ? $"{attached.Error.Code}: {attached.Error.Message}" : null);
        return attached.Value;
    }

    public static async Task<IPendingRequest<PriceQuote>> AskAsync(this RequesterInstance instance, RequestTarget target, string sku, TimeSpan timeout, int quantity = 1, SendOptions? options = null)
    {
        var sent = await instance.SendAsync<PriceQuery, PriceQuote>(target, new PriceQuery(sku, quantity), timeout, Caller, options);
        Assert.True(sent.IsSuccess, sent.IsFailure ? $"{sent.Error.Code}: {sent.Error.Message}" : null);
        return sent.Value;
    }

    /// <summary>Opens a delivery as a <see cref="PriceQuery"/> in a scope whose actor is <paramref name="actor"/>.</summary>
    public static async Task<IncomingRequest<PriceQuery>> OpenAsync(this MessagingTestHost host, GroupMember member, GroupDelivery delivery, string actor = Responder)
    {
        await using var scope = host.Scope(actor);
        var opened = scope.Get<RequestDeliveries>().Open<PriceQuery>(member, delivery);
        Assert.True(opened.IsSuccess, opened.IsFailure ? $"{opened.Error.Code}: {opened.Error.Message}" : null);
        return opened.Value;
    }

    /// <summary>The quote a test responder gives: the price is the quantity times 1.25, quoted by <paramref name="quotedBy"/>.</summary>
    public static PriceQuote QuoteFor(PriceQuery query, string quotedBy) => new(query.Sku, query.Quantity * 1.25m, quotedBy);

    /// <summary>Replies to each delivery then acks it; returns how many were answered.</summary>
    public static async Task<int> AnswerAsync(this MessagingTestHost host, GroupMember member, IReadOnlyList<GroupDelivery> deliveries, string quotedBy = "member")
    {
        foreach (var delivery in deliveries)
        {
            using var request = await host.OpenAsync(member, delivery);
            var replied = await request.ReplyAsync(QuoteFor(request.Request, quotedBy));
            Assert.True(replied.IsSuccess, replied.IsFailure ? replied.Error.Message : null);
        }

        await member.AckOkAsync(deliveries);
        return deliveries.Count;
    }

    public static T Ok<T>(this Result<T, RequestError> result) where T : notnull
    {
        Assert.True(result.IsSuccess, result.IsFailure ? $"{result.Error.Code}: {result.Error.Message}" : null);
        return result.Value;
    }

    public static T Ok<T>(this Result<T, IncomingRequestError> result) where T : notnull
    {
        Assert.True(result.IsSuccess, result.IsFailure ? $"{result.Error.Code}: {result.Error.Message}" : null);
        return result.Value;
    }

    public static RequestError Err<T>(this Result<T, RequestError> result) where T : notnull
    {
        Assert.True(result.IsFailure, "Expected a failure.");
        return result.Error;
    }

    public static async Task<List<RequestEnd>> RequestEndsAsync(this MessagingTestHost host)
    {
        await host.Rpc().Audit.FlushAsync().WaitAsync(TimeSpan.FromSeconds(30)); // a writer stuck retrying fails the test instead of hanging it
        await using var scope = host.Scope();
        return await scope.Db().RequestEnds.AsNoTracking().ToListAsync();
    }

    public static async Task<List<LateReplyView>> LateRepliesAsync(this MessagingTestHost host)
    {
        await host.Rpc().Audit.FlushAsync().WaitAsync(TimeSpan.FromSeconds(30)); // a writer stuck retrying fails the test instead of hanging it
        await using var scope = host.Scope();
        var db = scope.Db();
        var rows = await db.LateReplies.AsNoTracking().ToListAsync();
        var responders = await db.LateReplyResponders.AsNoTracking().ToDictionaryAsync(r => r.LateReplyId);
        var positions = await db.LateReplyPositions.AsNoTracking().ToDictionaryAsync(p => p.LateReplyId);
        var unstored = await db.UnstoredLateReplies.AsNoTracking().ToDictionaryAsync(u => u.LateReplyId);
        foreach (var row in rows.Where(r => unstored.ContainsKey(r.Id)))
        {
            Assert.False(responders.ContainsKey(row.Id) || positions.ContainsKey(row.Id)); // an unstored reply's responder is stored once, in its own subtype
            Assert.Equal((row.CorrelationId, row.ReasonCode), (unstored[row.Id].CorrelationId, unstored[row.Id].ReasonCode));
        }

        return [.. rows.OrderBy(r => r.Id).Select(r => new LateReplyView(r, responders.GetValueOrDefault(r.Id)?.RepliedBy ?? unstored.GetValueOrDefault(r.Id)?.RepliedBy, positions.GetValueOrDefault(r.Id)))];
    }

    public static async Task<List<CancelledRequestSkip>> SkipsAsync(this MessagingTestHost host)
    {
        await host.Rpc().Audit.FlushAsync().WaitAsync(TimeSpan.FromSeconds(30)); // a writer stuck retrying fails the test instead of hanging it
        await using var scope = host.Scope();
        return await scope.Db().CancelledRequestSkips.AsNoTracking().ToListAsync();
    }

    public static async Task<List<ReplyInboxRow>> InboxRowsAsync(this MessagingTestHost host)
    {
        await using var scope = host.Scope();
        return await scope.Db().ReplyInboxes.AsNoTracking().ToListAsync();
    }

    /// <summary>True when the task has finished; a task still waiting is not awaited.</summary>
    public static bool Ended(this Task task) => task.IsCompleted;
}
