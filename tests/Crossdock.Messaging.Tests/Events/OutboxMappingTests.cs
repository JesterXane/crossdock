using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Wire;
using Crossdock.Eventing.Outbox;
using Crossdock.Eventing.Wire;
using Microsoft.EntityFrameworkCore;
using static Crossdock.Messaging.Tests.Events.EventsHost;

namespace Crossdock.Messaging.Tests.Events;

/// <summary>
/// How an event's fields become outbox tables (no blobs, no JSON, no nullable columns): nested records go inline, an optional
/// field is a subtype table with a row only when it has a value, a list is a child table keyed by position; and the event
/// read back from those rows is the event that was written.
/// </summary>
public sealed class OutboxMappingTests
{
    [Fact]
    public void An_event_with_nested_optional_and_list_fields_maps_to_one_table_per_optional_or_list_field()
    {
        var layout = EventLayout.For<TestShipmentPlanned>();
        var tables = layout.Tables.ToDictionary(t => t.Name);
        const string root = "outbox_event_test_shipment_planned_v1";

        Assert.Equal(
            [root, root + "_note", root + "_priority", root + "_return_to", root + "_lines", root + "_lines_lot", root + "_tags"],
            layout.Tables.Select(t => t.Name));
        Assert.Equal(
            [("OutboxMessageId", typeof(Guid)), ("AggregateId", typeof(Guid)), ("ShipTo_Street", typeof(string)), ("ShipTo_City", typeof(string)),
                ("Weight", typeof(decimal)), ("DueAt", typeof(DateTimeOffset)), ("Mode", typeof(TestShipMode))],
            KeysThenColumns(tables[root]));
        Assert.Equal([("OutboxMessageId", typeof(Guid)), ("Value", typeof(string))], KeysThenColumns(tables[root + "_note"]));
        Assert.Equal([("OutboxMessageId", typeof(Guid)), ("Value", typeof(int))], KeysThenColumns(tables[root + "_priority"]));
        Assert.Equal([("OutboxMessageId", typeof(Guid)), ("Street", typeof(string)), ("City", typeof(string))], KeysThenColumns(tables[root + "_return_to"]));
        Assert.Equal([("OutboxMessageId", typeof(Guid)), ("Position", typeof(int)), ("Sku", typeof(string)), ("Quantity", typeof(int))], KeysThenColumns(tables[root + "_lines"]));
        Assert.Equal([("OutboxMessageId", typeof(Guid)), ("Position", typeof(int)), ("Value", typeof(string))], KeysThenColumns(tables[root + "_lines_lot"]));
        Assert.Equal([("OutboxMessageId", typeof(Guid)), ("Position", typeof(int)), ("Value", typeof(string))], KeysThenColumns(tables[root + "_tags"]));
        Assert.Equal(EventTableKind.Optional, tables[root + "_lines_lot"].Kind);
        Assert.Same(tables[root + "_lines"], tables[root + "_lines_lot"].Parent);
    }

    [Fact]
    public async Task Every_kind_of_field_round_trips_through_the_outbox_tables_to_the_handler()
    {
        var behaviour = new TestHandlerBehaviour();
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Behaviour = behaviour, ShipmentHandler = true });
        await EventuallyAsync(() => OutboxKillTests.RoutableAsync(host, TestShipmentPlanned.WireName), "the shipment handler subscribed");
        var due = new DateTimeOffset(2026, 12, 7, 9, 30, 0, 123, TimeSpan.Zero);
        TestShipmentPlanned[] written =
        [
            new(Guid.CreateVersion7(), new TestAddress("1 Dock Road", "Leeds"), "fragile", 3, new TestAddress("2 Yard Lane", "York"),
                [new TestLine("SKU-1", 2, "LOT-9"), new TestLine("SKU-2", 1, null), new TestLine("SKU-3", 5, "LOT-1")], ["cold", "heavy"], 12.345m, due, TestShipMode.Air),
            new(Guid.CreateVersion7(), new TestAddress("", "Hull"), null, null, null, [], [], 0m, due, TestShipMode.Ground),
            new(Guid.CreateVersion7(), new TestAddress("3 Quay", "Goole"), "", 0, null, [new TestLine("SKU-4", 0, "")], [""], -1.5m, due.AddDays(-1), TestShipMode.Ground),
        ];

        await using (var scope = host.Scope(Clerk))
        {
            var writer = scope.Get<OutboxWriter<TestProducerDbContext>>();
            foreach (var shipment in written)
                await writer.AddAsync(shipment);
            await scope.Get<TestProducerDbContext>().SaveChangesAsync();
        }

        await EventuallyAsync(() => behaviour.Shipments.Count == written.Length, "every shipment handled");
        foreach (var shipment in written)
        {
            var received = behaviour.Shipments.Single(s => s.AggregateId == shipment.AggregateId);
            Assert.Equal(WireMessages.Encode(shipment), WireMessages.Encode(received)); // every field, byte for byte
        }

        await EventuallyAsync(async () => await host.OutboxCountAsync() == 0, "the outbox emptied");
        foreach (var table in EventLayout.For<TestShipmentPlanned>().Tables)
            Assert.Equal(0, await RowsAsync(host, table.Name)); // every child row deleted with its event
    }

    [Fact]
    public async Task An_optional_field_has_a_row_only_when_it_has_a_value_and_a_list_has_one_row_per_item()
    {
        await using var host = await EventsHost.StartAsync(new EventsHostOptions { Dispatcher = false, Consumer = false });
        var full = new TestShipmentPlanned(Guid.CreateVersion7(), new TestAddress("1 Dock Road", "Leeds"), "fragile", 3, new TestAddress("2 Yard Lane", "York"),
            [new TestLine("SKU-1", 2, "LOT-9"), new TestLine("SKU-2", 1, null)], ["cold"], 1m, DateTimeOffset.UnixEpoch, TestShipMode.Air);
        var bare = new TestShipmentPlanned(Guid.CreateVersion7(), new TestAddress("", "Hull"), null, null, null, [], [], 0m, DateTimeOffset.UnixEpoch, TestShipMode.Ground);
        await using (var scope = host.Scope(Clerk))
        {
            var writer = scope.Get<OutboxWriter<TestProducerDbContext>>();
            await writer.AddAsync(full);
            await writer.AddAsync(bare);
            await scope.Get<TestProducerDbContext>().SaveChangesAsync();
        }

        const string root = "outbox_event_test_shipment_planned_v1";
        Assert.Equal(2, await RowsAsync(host, root));
        Assert.Equal(1, await RowsAsync(host, root + "_note"));
        Assert.Equal(1, await RowsAsync(host, root + "_priority"));
        Assert.Equal(1, await RowsAsync(host, root + "_return_to"));
        Assert.Equal(2, await RowsAsync(host, root + "_lines"));
        Assert.Equal(1, await RowsAsync(host, root + "_lines_lot"));
        Assert.Equal(1, await RowsAsync(host, root + "_tags"));

        // The dispatcher's read rebuilds exactly what was written.
        var published = new List<OutgoingEvent>();
        var probe = new RecordingProbe();
        await host.StopAsync();
        try
        {
            await using var restarted = await EventsHost.StartAsync(new EventsHostOptions
            {
                Reuse = host,
                Consumer = false,
                Probe = probe,
                WrapPublisher = inner => new FailingPublisher(inner, e =>
                {
                    lock (published)
                        published.Add(e);
                    return new EventPublishError(EventPublishErrorCode.Unavailable, "kept for the test");
                }),
            });
            await EventuallyAsync(() => { lock (published) return published.Select(p => p.AggregateId).Distinct().Count() == 2; }, "both events read");
            List<OutgoingEvent> seen;
            lock (published)
                seen = [.. published];
            Assert.Equal(WireMessages.Encode(full), seen.First(e => e.AggregateId == full.AggregateId).Payload);
            Assert.Equal(WireMessages.Encode(bare), seen.First(e => e.AggregateId == bare.AggregateId).Payload);
        }
        finally
        {
            await host.DisposeAsync();
        }
    }

    [Fact]
    public void Two_event_types_with_the_same_wire_name_and_version_are_refused()
    {
        _ = EventLayout.For<TestOrderPlaced>();
        var clash = Assert.ThrowsAny<Exception>(EventLayout.For<ClashingOrderPlaced>);
        Assert.Contains("'test.order-placed' v1 is already TestOrderPlaced", Innermost(clash).Message, StringComparison.Ordinal);
    }

    [Fact]
    public void An_event_without_a_wire_field_named_AggregateId_of_type_Guid_is_refused()
    {
        var missing = Assert.Throws<ArgumentException>(EventLayout.For<NoAggregateField>);
        Assert.Contains("AggregateId", missing.Message, StringComparison.Ordinal);
    }

    [Fact]
    public void Field_names_that_would_give_two_columns_one_name_are_refused()
    {
        var clash = Assert.Throws<ArgumentException>(EventLayout.For<CollidingColumns>);
        Assert.Contains("Ship_To", clash.Message, StringComparison.Ordinal);
    }

    private static Exception Innermost(Exception e) => e.InnerException is { } inner ? Innermost(inner) : e;

    private static List<(string, Type)> KeysThenColumns(EventTable table) =>
        [.. table.KeyColumns.Select(k => (k, k == EventLayout.MessageIdColumn ? typeof(Guid) : typeof(int))), .. table.Columns.Select(c => (c.Name, c.ClrType))];

    private static Task<int> RowsAsync(MessagingTestHost host, string table) =>
        host.ProducerAsync(db => db.Set<Dictionary<string, object>>(TestProducerDbContext.Prefix + table).CountAsync());

    public sealed record ClashingOrderPlaced([property: WireField(1)] Guid AggregateId) : IEvent
    {
        public static string WireName => "test.order-placed";

        public static ushort WireVersion => 1;

        public static string AggregateType => "test-order";
    }

    public sealed record NoAggregateField([property: WireField(1)] Guid OrderId) : IEvent
    {
        public static string WireName => "test.no-aggregate";

        public static ushort WireVersion => 1;

        public static string AggregateType => "test-order";

        public Guid AggregateId => OrderId;
    }

    public sealed record ShipPart([property: WireField(1)] string To);

    public sealed record CollidingColumns(
        [property: WireField(1)] Guid AggregateId, [property: WireField(2)] ShipPart Ship, [property: WireField(3)] string Ship_To) : IEvent
    {
        public static string WireName => "test.colliding";

        public static ushort WireVersion => 1;

        public static string AggregateType => "test-order";
    }
}
