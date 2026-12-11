using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Messaging.Groups;
using Crossdock.Messaging.RequestReply;
using Crossdock.Messaging.Tests.Groups;
using Crossdock.Messaging.Tests.RequestReply;
using Microsoft.Extensions.Time.Testing;
using static Crossdock.Messaging.Tests.RequestReply.RequestReplyTestKit;

namespace Crossdock.Messaging.Tests;

public partial class QueryPlanTests
{
    [Fact]
    public async Task Every_request_reply_inbox_cancel_and_audit_query_searches_an_index_and_never_scans_a_table()
    {
        var recorder = new SqlRecorder();
        var time = new FakeTimeProvider(Start);
        var host = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = time, BackgroundServices = false, ExtraInterceptors = [recorder] });
        try
        {
            recorder.Clear(); // ignore the migration's statements
            await host.CreateTopicAsync("t", 1);
            await host.DeclareQueueAsync("q");
            await host.CreateGroupAsync("g", topics: ["t"], queues: ["q"]);
            var member = await host.JoinAsync("g");
            var web = await host.AttachAsync("web-1");
            var answered = await web.AskAsync(new RequestTarget.Topic("t"), "SKU-1", TimeSpan.FromMinutes(1));
            var late = await web.AskAsync(new RequestTarget.Queue("q"), "SKU-2", TimeSpan.FromMinutes(1));
            var skipped = await web.AskAsync(new RequestTarget.Topic("t"), "SKU-3", TimeSpan.FromMinutes(1));
            var cancelledLate = await web.AskAsync(new RequestTarget.Queue("q"), "SKU-4", TimeSpan.FromMinutes(1));
            await skipped.CancelAsync();
            var deliveries = member.PollOk();
            await host.AnswerAsync(member, [.. deliveries.Where(d => RpcHeaders.CorrelationOf(d.Message.Headers) == answered.CorrelationId)]);
            await cancelledLate.CancelAsync();
            time.Advance(TimeSpan.FromMinutes(1)); // the queued one times out
            await host.AnswerAsync(member, [.. deliveries.Where(d => RpcHeaders.CorrelationOf(d.Message.Headers) != answered.CorrelationId)]); // late: TIMED_OUT, CANCELLED
            await host.Rpc().Audit.FlushAsync();
            var other = await host.AttachAsync("web-2");
            await other.AskAsync(new RequestTarget.Topic("t"), "SKU-5", TimeSpan.FromSeconds(1));
            var goneInbox = other.Inbox!.Id;
            await other.DetachAsync(); // deletes its inbox
            await host.Rpc().ReplyAsync(goneInbox, Guid.Parse("01938c2e-1111-7222-8333-444455556666"), ReplyStatus.Ok, [1], "svc:x"); // unstored: its natural key is looked up
            await host.Rpc().ReplyAsync(goneInbox, Guid.Parse("01938c2e-1111-7222-8333-444455556666"), ReplyStatus.Ok, [1], "svc:x");
            await host.Rpc().Audit.FlushAsync();
            await AssertNoTableScansAsync(host, recorder);

            await host.StopAsync(); // a restart rebuilds the cancel set, reconciles CANCELLED rows and loads the inboxes
            var restarted = await MessagingTestHost.StartAsync(new MessagingTestHostOptions { Time = time, BackgroundServices = false, ExtraInterceptors = [recorder], Reuse = host });
            recorder.Clear(); // loading every inbox at startup reads the whole (small) table once, like the other startup loads
            var responder = await restarted.JoinAsync("g");
            await restarted.AnswerAsync(responder, responder.PollOk()); // replies to the kept inbox
            await restarted.AttachAsync("web-3");
            time.Advance(RequestReplyOptions.DefaultInboxSessionTimeout);
            await restarted.Rpc().TickAsync(); // the kept inbox expires
            await restarted.Rpc().Audit.FlushAsync();
            await AssertNoTableScansAsync(restarted, recorder);
            await restarted.StopAsync();
        }
        finally
        {
            await host.DisposeAsync();
        }
    }
}
