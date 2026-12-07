using Crossdock.Messaging.Groups.Offsets;
using Crossdock.Messaging.RequestReply;
using Crossdock.Messaging.Scheduling;
using Crossdock.Messaging.Storage;

namespace Crossdock.Messaging.Tests.RequestReply;

/// <summary>
/// The MSG 8 formats, byte for byte (golden), as Messaging-Storage-Format documents them: the reserved <c>__rpc.</c> headers
/// of a request and a reply, a cancel-log record, and an inbox read position (type 5 in __consumer_offsets). Every later version must still read these bytes.
/// </summary>
public sealed class RequestReplyFormatTests
{
    private static readonly Guid Correlation = Guid.Parse("01938c2e-1111-7222-8333-444455556666");
    private static readonly Guid Inbox = Guid.Parse("01938c2e-aaaa-7bbb-8ccc-ddddeeeeffff");

    [Fact]
    public void A_request_and_a_reply_carry_the_documented_headers()
    {
        var request = RpcHeaders.ForRequest(Correlation, Inbox);
        Assert.Equal(
            [("__rpc.version", "01"), ("__rpc.correlation-id", "01938C2E111172228333444455556666"), ("__rpc.reply-to", "01938C2EAAAA7BBB8CCCDDDDEEEEFFFF")],
            request.Select(h => (h.Key, Convert.ToHexString(h.Value!))));

        var reply = RpcHeaders.ForReply(Correlation, ReplyStatus.DeadLettered, "svc:a");
        Assert.Equal(
            [("__rpc.version", "01"), ("__rpc.correlation-id", "01938C2E111172228333444455556666"), ("__rpc.replied-by", "7376633A61"), ("__rpc.status", "01")],
            reply.Select(h => (h.Key, Convert.ToHexString(h.Value!))));

        RecordHeader[] withDeadline = [.. request, new(ReservedHeaders.ExpiresAt, ReservedHeaders.EncodeExpiry(1_796_601_600_000))];
        Assert.Equal(new RequestStamp(Correlation, Inbox, 1_796_601_600_000), RpcHeaders.RequestOf(withDeadline));
        Assert.Equal(new ReplyStamp(Correlation, ReplyStatus.DeadLettered, "svc:a"), RpcHeaders.ReplyOf(reply));
    }

    [Fact]
    public void An_inbox_read_position_is_written_as_offsets_record_type_5_in_the_type_1_version_2_layout()
    {
        var partition = Guid.Parse("01938c2e-0000-7000-8000-0000000000ff");
        var key = new OffsetKey(Inbox, partition, OffsetRecord.InboxReadType);

        var keyBytes = OffsetRecord.EncodeKey(key);
        var valueBytes = OffsetRecord.EncodeValue(new OffsetSnapshot(3, 1_796_601_600_000, []), OffsetRecord.InboxReadType);

        Assert.Equal("01" + "05" + "01938C2EAAAA7BBB8CCCDDDDEEEEFFFF" + "01938C2E00007000800000000000" + "00FF", Convert.ToHexString(keyBytes));
        Assert.Equal(
            "02" + "0000000000000003" + "000001A24DCCD800" + "00000000" + "00000000" + "00000000", // version 2; no ranges, retries or parks
            Convert.ToHexString(valueBytes));
        Assert.Equal(key, OffsetRecord.DecodeKey(keyBytes));
        var decoded = OffsetRecord.DecodeValue(valueBytes, OffsetRecord.InboxReadType);
        Assert.Equal((3L, 1_796_601_600_000L), (decoded.Committed, decoded.CommittedAtMs));
        Assert.Empty(decoded.Acked);
        Assert.Empty(decoded.Parks);
        Assert.Throws<LogCorruptionException>(() => OffsetRecord.DecodeValue([1, .. valueBytes[1..]], OffsetRecord.InboxReadType)); // type 5 has no version 1
        Assert.False(OffsetRecord.IsGroupType(OffsetRecord.InboxReadType));
    }

    [Fact]
    public void Headers_of_another_version_or_with_a_wrong_length_are_not_a_request()
    {
        var request = RpcHeaders.ForRequest(Correlation, Inbox);
        Assert.Null(RpcHeaders.RequestOf([new RecordHeader(RpcHeaders.Version, [2]), .. request[1..]]));
        Assert.Null(RpcHeaders.RequestOf(request[1..])); // no version
        Assert.Null(RpcHeaders.RequestOf([request[0], new RecordHeader(RpcHeaders.CorrelationId, new byte[15]), request[2]]));
        Assert.Null(RpcHeaders.ReplyOf([.. RpcHeaders.ForReply(Correlation, ReplyStatus.Ok, "a")[..3], new RecordHeader(RpcHeaders.Status, [2])]));
        Assert.Null(RpcHeaders.RequestOf(null));
    }

    [Fact]
    public void A_cancel_log_record_is_written_in_the_documented_v1_layout()
    {
        var target = Guid.Parse("01938c2e-0000-7000-8000-00000000abcd");
        var entry = new CancelEntry(Correlation, 1_796_601_720_000, 1_796_601_605_000, "ops:x", Inbox, TargetKind.Queue, target, 120_000);
        var record = CancelLogFormat.Record(entry);

        Assert.Equal("01938C2E111172228333444455556666", Convert.ToHexString(record.Key!));
        Assert.Equal(
            "01" + "000001A24DCEACC0" + "000001A24DCCEB88" + "01938C2EAAAA7BBB8CCCDDDDEEEEFFFF" + "02" + "01938C2E00007000800000000000ABCD"
            + "000000000001D4C0" + "6F70733A78",
            Convert.ToHexString(record.Value!));
        Assert.Equal(1_796_601_605_000, record.Timestamp);
        Assert.Null(record.Headers);

        var decoded = CancelLogFormat.Decode(new LogRecord(0, 0, record.Key, record.Value, []));
        Assert.Equal(entry, decoded);
        Assert.Null(CancelLogFormat.Tombstone(Correlation, 1).Value);
        Assert.Throws<LogCorruptionException>(() => CancelLogFormat.Decode(new LogRecord(0, 0, record.Key, [2, .. record.Value![1..]], [])));
    }
}
