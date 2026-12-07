using Crossdock.Messaging.Data;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.Groups.Retries;
using Crossdock.Messaging.Startup;
using Microsoft.EntityFrameworkCore;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.TopicTestKit;

namespace Crossdock.Messaging.Tests.Groups;

/// <summary>MSG 5 retries: the backoff schedule and its jitter, the retry policy per subscription, and parking a key.</summary>
public sealed class RetryTests : IAsyncLifetime
{
    private readonly FakeTimeProvider _time = new(GroupTestKit.Start);
    private MessagingTestHost _host = null!;

    public async Task InitializeAsync() =>
        _host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = _time, Jitter = FixedJitter.Full, BackgroundServices = false });

    public async Task DisposeAsync() => await _host.DisposeAsync();

    // ---- The backoff ----

    [Fact]
    public void The_default_backoff_starts_at_1_s_doubles_and_is_capped_at_60_s()
    {
        var policy = RetryPolicy.Default;

        Assert.Equal((5, 1_000L, 2.0, 60_000L), (policy.MaxAttempts, policy.InitialBackoffMs, policy.BackoffMultiplier, policy.MaxBackoffMs));
        Assert.Equal(
            [1_000L, 2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000, 60_000],
            Enumerable.Range(1, 9).Select(policy.BackoffMs));
        Assert.Equal(60_000, policy.BackoffMs(10_000)); // no overflow far past the cap
        Assert.Equal(3_000, (policy with { BackoffMultiplier = 1, InitialBackoffMs = 3_000 }).BackoffMs(7));
    }

    [Fact]
    public void Full_jitter_waits_from_0_to_the_backoff_both_included_and_averages_half_of_it()
    {
        var policy = RetryPolicy.Default;
        Assert.Equal(0, RetryBackoff.WaitMs(policy, 3, FixedJitter.None));
        Assert.Equal(4_000, RetryBackoff.WaitMs(policy, 3, FixedJitter.Full));
        Assert.Equal(0, RetryBackoff.WaitMs(policy with { InitialBackoffMs = 0, MaxBackoffMs = 0 }, 1, FixedJitter.Full));

        var jitter = new SeededJitter(42);
        for (var failed = 1; failed <= 8; failed++)
        {
            var backoff = policy.BackoffMs(failed);
            var waits = Enumerable.Range(0, 10_000).Select(_ => RetryBackoff.WaitMs(policy, failed, jitter)).ToList();
            Assert.All(waits, w => Assert.InRange(w, 0, backoff));
            Assert.InRange(waits.Average(), backoff * 0.45, backoff * 0.55);
            Assert.True(waits.Min() < backoff * 0.01 && waits.Max() > backoff * 0.99, $"the waits after {failed} failures span 0 to {backoff} ms");
        }
    }

    [Fact]
    public void A_policy_outside_its_limits_is_refused()
    {
        Assert.Empty(RetryPolicy.Default.Validate());
        Assert.Single((RetryPolicy.Default with { MaxAttempts = 0 }).Validate());
        Assert.Single((RetryPolicy.Default with { MaxAttempts = 1_001 }).Validate());
        Assert.Single((RetryPolicy.Default with { InitialBackoffMs = -1 }).Validate());
        Assert.Single((RetryPolicy.Default with { BackoffMultiplier = 0.5 }).Validate());
        Assert.Single((RetryPolicy.Default with { BackoffMultiplier = 10.5 }).Validate());
        Assert.Single((RetryPolicy.Default with { BackoffMultiplier = double.NaN }).Validate());
        Assert.Single((RetryPolicy.Default with { InitialBackoffMs = 5_000, MaxBackoffMs = 4_000 }).Validate());
        Assert.Single((RetryPolicy.Default with { MaxBackoffMs = RetryPolicy.MaxBackoffLimitMs + 1 }).Validate());
        Assert.Empty((RetryPolicy.Default with { MaxAttempts = 1, InitialBackoffMs = 0, BackoffMultiplier = 1, MaxBackoffMs = 0 }).Validate());
    }

    // ---- The policy per subscription ----

    [Fact]
    public async Task Subscribing_writes_the_default_policy_and_SetRetryPolicy_changes_one_subscription_only()
    {
        await _host.CreateTopicAsync("a", 1);
        await _host.CreateTopicAsync("b", 1);
        await _host.CreateGroupAsync("g", topics: ["a", "b"]);

        var strict = new RetryPolicy { MaxAttempts = 2, InitialBackoffMs = 100, BackoffMultiplier = 3, MaxBackoffMs = 500 };
        var set = await _host.GroupAsync(c => c.HandleAsync(new SetRetryPolicy("g", new SubscriptionTarget.Topic("a"), strict)));

        Assert.True(set.IsSuccess, set.IsFailure ? set.Error.Message : null);
        Assert.Equal(strict, set.Value.Retry);
        await using var scope = _host.Scope();
        var definition = (await scope.Get<GroupRegistry>().FindAsync("g"))!;
        Assert.Equal(strict, definition.Subscriptions.Single(s => s.TopicName == "a").Retry);
        Assert.Equal(RetryPolicy.Default, definition.Subscriptions.Single(s => s.TopicName == "b").Retry);
        Assert.Equal(2, await scope.Db().SubscriptionRetryPolicies.CountAsync());
    }

    [Fact]
    public async Task SetRetryPolicy_returns_a_typed_error_for_a_bad_policy_an_unknown_group_or_a_topic_not_read()
    {
        await _host.CreateTopicAsync("a", 1);
        await _host.CreateTopicAsync("other", 1);
        await _host.CreateGroupAsync("g", topics: ["a"]);

        var bad = await _host.GroupAsync(c => c.HandleAsync(new SetRetryPolicy("g", new SubscriptionTarget.Topic("a"), RetryPolicy.Default with { MaxAttempts = 0 })));
        var noGroup = await _host.GroupAsync(c => c.HandleAsync(new SetRetryPolicy("nope", new SubscriptionTarget.Topic("a"), RetryPolicy.Default)));
        var notRead = await _host.GroupAsync(c => c.HandleAsync(new SetRetryPolicy("g", new SubscriptionTarget.Topic("other"), RetryPolicy.Default)));
        var noTopic = await _host.GroupAsync(c => c.HandleAsync(new SetRetryPolicy("g", new SubscriptionTarget.Topic("missing"), RetryPolicy.Default)));

        Assert.Equal(GroupErrorCode.InvalidRetryPolicy, bad.Error.Code);
        Assert.Equal(GroupErrorCode.GroupNotFound, noGroup.Error.Code);
        Assert.Equal(GroupErrorCode.NotSubscribed, notRead.Error.Code);
        Assert.Equal(GroupErrorCode.TopicNotFound, noTopic.Error.Code);
    }

    [Fact]
    public async Task Unsubscribing_deletes_the_policy_with_the_subscription()
    {
        await _host.CreateTopicAsync("a", 1);
        await _host.CreateGroupAsync("g", topics: ["a"]);

        await _host.GroupAsync(c => c.HandleAsync(new Unsubscribe("g", new SubscriptionTarget.Topic("a"))));

        await using var scope = _host.Scope();
        Assert.Equal(0, await scope.Db().SubscriptionRetryPolicies.CountAsync());
    }

    [Fact]
    public async Task Startup_gives_a_subscription_without_a_policy_the_defaults_once_and_the_change_log_records_it()
    {
        await _host.CreateTopicAsync("a", 1);
        await _host.CreateGroupAsync("g", topics: ["a"]);
        await using (var scope = _host.Scope("test:setup"))
        {
            var db = scope.Db();
            db.SubscriptionRetryPolicies.RemoveRange(await db.SubscriptionRetryPolicies.ToListAsync());
            await db.SaveChangesAsync(); // as before the MSG 5 migration: a subscription with no policy
        }

        await using (var scope = _host.Scope("system:startup"))
        {
            Assert.Equal(1, await MessagingDatabaseMigrator.BackfillRetryPoliciesAsync(scope.Db()));
            Assert.Equal(0, await MessagingDatabaseMigrator.BackfillRetryPoliciesAsync(scope.Db()));
        }

        await using var check = _host.Scope();
        var row = await check.Db().SubscriptionRetryPolicies.SingleAsync();
        Assert.Equal(RetryPolicy.Default, RetryPolicyRows.ToPolicy(row));
        var inserts = await check.Db().Set<Crossdock.Infrastructure.ChangeLog.Change>()
            .Where(c => c.TableName == MessagingDbContext.Prefix + "subscription_retry_policies")
            .Select(c => c.Operation)
            .ToListAsync();
        Assert.Equal(2, inserts.Count(o => o == Crossdock.Infrastructure.ChangeLog.ChangeOperations.Insert)); // the subscribe, then the backfill
    }

    // ---- Retries and parking ----

    [Fact]
    public async Task A_failing_message_waits_1_2_4_8_s_between_attempts_and_its_key_waits_with_it()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        await _host.PublishAsync("t", [Message(1, 0), Message(1, 1)]);
        var member = await _host.JoinAsync("g");

        var waits = new List<long>();
        var delivery = Assert.Single(member.PollOk());
        for (var attempt = 1; attempt < 5; attempt++)
        {
            Assert.Equal(attempt, delivery.Attempt);
            var failedAt = _time.GetUtcNow();
            Assert.True((await member.NackAsync(delivery, reason: "handler threw")).IsSuccess);
            IReadOnlyList<GroupDelivery> next;
            while ((next = member.PollOk()).Count == 0)
            {
                _time.Advance(TimeSpan.FromMilliseconds(100));
                Assert.True(_time.GetUtcNow() - failedAt <= TimeSpan.FromMinutes(1), "the retry never came");
            }

            waits.Add((long)(_time.GetUtcNow() - failedAt).TotalMilliseconds);
            delivery = Assert.Single(next);
            Assert.Equal(Message(1, 0).Value, delivery.Message.Value); // never the key's later message first
        }

        Assert.Equal([1_000L, 2_000, 4_000, 8_000], waits);
    }

    [Fact]
    public async Task A_nack_with_its_own_delay_waits_that_delay_and_still_counts_as_an_attempt()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        await _host.PublishAsync("t", [Message(1, 0)]);
        var member = await _host.JoinAsync("g");

        var first = Assert.Single(member.PollOk());
        Assert.True((await member.NackAsync(first, TimeSpan.FromMilliseconds(250))).IsSuccess);
        _time.Advance(TimeSpan.FromMilliseconds(249));
        Assert.Empty(member.PollOk());
        _time.Advance(TimeSpan.FromMilliseconds(1));

        Assert.Equal(2, Assert.Single(member.PollOk()).Attempt);
        Assert.Equal(1, _host.Get<GroupCoordinator>().Running.Single().FailedAttempts);
    }

    [Fact]
    public async Task An_expired_lease_is_a_failed_attempt_but_a_member_that_leaves_is_not()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        await _host.PublishAsync("t", [Message(1, 0)]);
        var a = await _host.JoinAsync("g");
        var runtime = _host.Get<GroupCoordinator>().Running.Single();

        Assert.Single(a.PollOk());
        _time.Advance(TimeSpan.FromSeconds(30)); // the visibility timeout: failed attempt 1, then a 1 s backoff
        runtime.Tick();
        Assert.Empty(a.PollOk());
        _time.Advance(TimeSpan.FromSeconds(1));
        var second = Assert.Single(a.PollOk());
        Assert.Equal((2, 1L), (second.Attempt, runtime.FailedAttempts));

        var b = await _host.JoinAsync("g");
        a.Leave(); // not the message's fault: delivered again at once, as attempt 2 again
        var again = Assert.Single(b.PollOk());
        Assert.Equal((2, 1L), (again.Attempt, runtime.FailedAttempts));
    }

    [Fact]
    public async Task After_the_most_attempts_the_key_is_parked_its_later_messages_wait_and_100_other_keys_finish()
    {
        await _host.CreateTopicAsync("t", 1);
        await _host.CreateGroupAsync("g", topics: ["t"]);
        var records = new List<Storage.AppendRecord>();
        for (var seq = 0; seq < 3; seq++)
        {
            records.Add(Message(0, seq)); // key 0 is poisoned at sequence 0
            for (var k = 1; k <= 100; k++)
                records.Add(Message(k, seq));
        }

        await _host.PublishAsync("t", records);
        var member = await _host.JoinAsync("g");
        var runtime = _host.Get<GroupCoordinator>().Running.Single();

        var processed = new List<GroupDelivery>();
        var poisonAttempts = 0;
        for (var round = 0; round < 1_000 && runtime.Parked.Count == 0; round++)
        {
            foreach (var delivery in member.PollOk())
            {
                if (delivery.KeyText() == Key(0))
                {
                    poisonAttempts++;
                    Assert.True((await member.NackAsync(delivery, reason: "cannot parse")).IsSuccess);
                }
                else
                {
                    processed.Add(delivery);
                    await member.AckOkAsync([delivery]);
                }
            }

            _time.Advance(TimeSpan.FromMilliseconds(500));
        }

        processed.AddRange(await member.DrainAsync());
        var parked = Assert.Single(runtime.Parked);
        Assert.Equal(5, poisonAttempts);
        Assert.Equal((Key(0), 0L, 5, FailureKind.Nack, "cannot parse"), (System.Text.Encoding.UTF8.GetString(parked.Key!), parked.Offset, parked.Cause!.Attempts, parked.Cause.Kind, parked.Cause.Detail));
        Assert.Equal(300, processed.Count); // every message of the 100 other keys
        Assert.DoesNotContain(processed, d => d.KeyText() == Key(0)); // key 0's later messages are held
        GroupTestKit.AssertPerKeyOrder(processed, 3);

        _time.Advance(TimeSpan.FromMinutes(10));
        Assert.Empty(member.PollOk()); // still parked
    }
}
