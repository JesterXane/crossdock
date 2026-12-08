using System.Globalization;
using Crossdock.Messaging.Demo;
using Crossdock.Messaging.Demo.Scenarios;

// The Messaging demo, narrated step by step: the storage engine (MSG 1), topics and partitions (MSG 2) and routing
// exchanges (MSG 3), consumer groups (MSG 4), poison isolation with dead letters (MSG 5), replay and reprocessing (MSG 6),
// delayed, TTL and priority messages (MSG 7), request/reply (MSG 8) and the transactional outbox and inbox (MSG 9).
//   dotnet run --project demos/Crossdock.Messaging.Demo -- [scenario] [--pace <factor>] [--no-color]
// Scenarios: crash-recovery, compaction (MSG 1); hash-ranges, live-split, merge, per-key-order, autoscale, or partitions for
// all five (MSG 2); exchange-types, runtime-binding, store-once, replay, unroutable, exchange-tree, or exchanges for all six
// (MSG 3); head-of-line, member-kill, rebalance, split-consume, lag-split, or groups for all five (MSG 4); poison, parked,
// restart, redrive, filters, or dead-letters for all five (MSG 5); rewind-time, rewind-split, start-position, shadow,
// replay-audit, or reprocessing for all five (MSG 6); schedule, cancel, ttl, priority, or scheduling for all four (MSG 7);
// rpc, rpc-timeout, rpc-cancel, or request-reply for all three (MSG 8); outbox-restart, outbox-duplicate, outbox-poison,
// outbox-rollback, or outbox for all four (MSG 9); all (the default) runs every one.
// --pace scales the pauses between steps (1 by default, 0 for none). Logs are written to a temporary directory and deleted
// afterwards. "child-writer" is the writer process the crash-recovery scenario starts, and "child-member" the member process
// the member-kill scenario starts; they are not meant to be run by hand.
if (args is [ChildWriter.Command, ..])
    return ChildWriter.Run(args);
if (args is [ChildMember.Command, ..])
    return ChildMember.Run(args);

var scenario = "all";
var pace = 1.0;
var color = Environment.GetEnvironmentVariable("NO_COLOR") is null or "";
for (var i = 0; i < args.Length; i++)
{
    switch (args[i])
    {
        case "crash-recovery" or "compaction" or "hash-ranges" or "live-split" or "merge" or "per-key-order" or "autoscale" or "partitions"
            or "exchange-types" or "runtime-binding" or "store-once" or "replay" or "unroutable" or "exchange-tree" or "exchanges"
            or "head-of-line" or "member-kill" or "rebalance" or "split-consume" or "lag-split" or "groups"
            or "poison" or "parked" or "restart" or "redrive" or "filters" or "dead-letters"
            or "rewind-time" or "rewind-split" or "start-position" or "shadow" or "replay-audit" or "reprocessing"
            or "schedule" or "cancel" or "ttl" or "priority" or "scheduling"
            or "rpc" or "rpc-timeout" or "rpc-cancel" or "request-reply"
            or "outbox-restart" or "outbox-duplicate" or "outbox-poison" or "outbox-rollback" or "outbox" or "all":
            scenario = args[i];
            break;
        case "--pace" when i + 1 < args.Length && double.TryParse(args[i + 1], NumberStyles.Float, CultureInfo.InvariantCulture, out var p) && p >= 0:
            pace = p;
            i++;
            break;
        case "--no-color":
            color = false;
            break;
        default:
            Console.Error.WriteLine("usage: [crash-recovery | compaction | hash-ranges | live-split | merge | per-key-order | autoscale | partitions | exchange-types | runtime-binding | store-once | replay | unroutable | exchange-tree | exchanges | head-of-line | member-kill | rebalance | split-consume | lag-split | groups | poison | parked | restart | redrive | filters | dead-letters | rewind-time | rewind-split | start-position | shadow | replay-audit | reprocessing | schedule | cancel | ttl | priority | scheduling | rpc | rpc-timeout | rpc-cancel | request-reply | outbox-restart | outbox-duplicate | outbox-poison | outbox-rollback | outbox | all] [--pace <factor>] [--no-color]");
            return 2;
    }
}

return DemoRunner.Run(scenario, new Narrator(Console.Out, color, pace)) ? 0 : 1;
