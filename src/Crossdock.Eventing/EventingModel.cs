using System.Globalization;
using Crossdock.Wire.Events;
using Crossdock.Wire.Requests;
using Crossdock.Eventing.Inbox;
using Crossdock.Eventing.Outbox;
using Crossdock.Infrastructure.Normalization;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.Metadata;
using Microsoft.EntityFrameworkCore.Storage.ValueConversion;

namespace Crossdock.Eventing;

/// <summary>
/// MSG 9: maps the outbox and inbox tables into a module's DbContext, with the module's table prefix. Opt-in: a module that
/// publishes events calls <see cref="ApplyOutbox"/> and maps each event it raises with <see cref="OutboxEvent{TEvent}"/> (and
/// each older version still waiting in its outbox with <see cref="OutboxEventDraining{TEvent}"/>); a module that handles
/// events calls <see cref="ApplyInbox"/>.
/// </summary>
public static class EventingModel
{
    /// <summary>The outbox header table's name after the module prefix; its full name is where every outbox reader finds the prefix.</summary>
    public const string OutboxMessagesTable = "outbox_messages";

    /// <summary>An event table's annotation: the event's wire name.</summary>
    public const string EventNameAnnotation = "Crossdock:Outbox:EventName";

    /// <summary>An event table's annotation: the event's wire version.</summary>
    public const string EventVersionAnnotation = "Crossdock:Outbox:EventVersion";

    /// <summary>An event table's annotation, true when the version is only drained (published, never written).</summary>
    public const string EventDrainingAnnotation = "Crossdock:Outbox:Draining";

    /// <summary>A decimal as its invariant text, which keeps its scale (the wire format encodes the scale).</summary>
    private static readonly ValueConverter<decimal, string> DecimalText = new(
        value => value.ToString(CultureInfo.InvariantCulture),
        text => decimal.Parse(text, NumberStyles.AllowLeadingSign | NumberStyles.AllowDecimalPoint | NumberStyles.AllowExponent, CultureInfo.InvariantCulture));

    /// <summary>
    /// A double as its IEEE 754 bit pattern (a 64-bit integer). SQLite stores a NaN as NULL and may store an integral REAL as
    /// an integer, losing the sign of -0.0; the bits keep every double exactly, so the event rebuilt is the event written.
    /// </summary>
    private static readonly ValueConverter<double, long> DoubleBits = new(
        value => BitConverter.DoubleToInt64Bits(value),
        bits => BitConverter.Int64BitsToDouble(bits));

    public static ModelBuilder ApplyOutbox(this ModelBuilder modelBuilder, string tablePrefix)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(tablePrefix);

        modelBuilder.Entity<OutboxAggregateSequence>(b =>
        {
            b.ToTable(tablePrefix + "outbox_aggregate_sequences");
            b.HasKey(e => e.AggregateId);
            b.Property(e => e.AggregateId).ValueGeneratedNever();
            b.Property(e => e.AggregateType).HasMaxLength(128);
            b.Property(e => e.LastSequence).IsConcurrencyToken();
            b.HasFunctionalDependency(e => e.AggregateId, e => new { e.AggregateType, e.LastSequence });
        });

        modelBuilder.Entity<OutboxMessage>(b =>
        {
            b.ToTable(tablePrefix + OutboxMessagesTable);
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).ValueGeneratedNever();
            b.Property(e => e.EventName).HasMaxLength(128);
            b.HasOne<OutboxAggregateSequence>().WithMany().HasForeignKey(e => e.AggregateId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => new { e.AggregateId, e.AggregateSequence }).IsUnique();
            b.HasBusinessKey(e => new { e.AggregateId, e.AggregateSequence });
            b.HasFunctionalDependency(e => e.Id, e => new { e.AggregateId, e.AggregateSequence, e.EventName, e.EventVersion, e.OccurredAt, e.CorrelationId });
            b.HasFunctionalDependency(e => new { e.AggregateId, e.AggregateSequence }, e => e.Id);
            b.HasQueryPath("dispatch-aggregate", e => e.AggregateId);
        });

        return modelBuilder;
    }

    public static ModelBuilder ApplyInbox(this ModelBuilder modelBuilder, string tablePrefix)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(tablePrefix);

        modelBuilder.Entity<InboxHandler>(b =>
        {
            b.ToTable(tablePrefix + "inbox_handlers");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).ValueGeneratedNever();
            b.Property(e => e.Name).HasMaxLength(128);
            b.HasIndex(e => e.Name).IsUnique();
            b.HasBusinessKey(e => e.Name);
            b.HasFunctionalDependency(e => e.Id, e => e.Name);
            b.HasFunctionalDependency(e => e.Name, e => e.Id);
        });

        modelBuilder.Entity<InboxMessage>(b =>
        {
            b.ToTable(tablePrefix + "inbox_messages");
            b.HasKey(e => new { e.HandlerId, e.MessageId });
            b.HasOne<InboxHandler>().WithMany().HasForeignKey(e => e.HandlerId).OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(e => new { e.HandlerId, e.MessageId }, e => e.HandledAt);
            b.HasQueryPath("handled", e => new { e.HandlerId, e.MessageId });
            b.HasIndex(e => new { e.HandlerId, e.HandledAt });
            b.HasQueryPath("forget", e => new { e.HandlerId, e.HandledAt });
        });

        // A position holds one record, so (handler, partition, offset) determines the message. The table has no other
        // dependency: the handler is part of the key because the inbox does not assume a partition id is unique across
        // handlers (it is the broker's id, reported per subscription).
        modelBuilder.Entity<InboxMessagePosition>(b =>
        {
            b.ToTable(tablePrefix + "inbox_message_positions");
            b.HasKey(e => new { e.HandlerId, e.QueuePartitionId, e.QueueOffset });
            b.HasOne<InboxMessage>().WithMany().HasForeignKey(e => new { e.HandlerId, e.MessageId }).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => new { e.HandlerId, e.MessageId });
            b.HasFunctionalDependency(e => new { e.HandlerId, e.QueuePartitionId, e.QueueOffset }, e => e.MessageId);
            b.HasQueryPath("prune", e => new { e.HandlerId, e.QueuePartitionId });
            b.HasQueryPath("positions-of-message", e => new { e.HandlerId, e.MessageId });
        });

        return modelBuilder;
    }

    /// <summary>
    /// Maps the tables of <typeparamref name="TEvent"/>, the version of the event the module writes now (see
    /// <see cref="EventLayout"/>; one set of tables per version, <c>outbox_event_&lt;name&gt;_v&lt;version&gt;</c>), as EF property-bag
    /// entities mapped by convention from its [WireField]s. Call <see cref="ApplyOutbox"/> first. One version of a wire name
    /// is the current one; older versions still waiting in the outbox are mapped with <see cref="OutboxEventDraining{TEvent}"/>.
    /// </summary>
    public static ModelBuilder OutboxEvent<TEvent>(this ModelBuilder modelBuilder)
        where TEvent : IEvent => MapEvent<TEvent>(modelBuilder, draining: false);

    /// <summary>
    /// Keeps an older version of an event mapped while its rows drain from the outbox: the dispatcher publishes each such row
    /// as written (its own version, which consumers upgrade with the MSG 8 upgraders), but the outbox writer refuses to write
    /// it. <typeparamref name="TEvent"/> is the old version's type (the one its upgrader reads). Remove the call, in a later
    /// release, once no row of that version is left.
    /// </summary>
    public static ModelBuilder OutboxEventDraining<TEvent>(this ModelBuilder modelBuilder)
        where TEvent : IEvent => MapEvent<TEvent>(modelBuilder, draining: true);

    /// <summary>
    /// The table prefix the outbox was mapped with (<see cref="ApplyOutbox"/>), read from the model: the one source every
    /// outbox reader and writer uses. Throws when the model has no outbox.
    /// </summary>
    public static string OutboxPrefixOf(IReadOnlyModel model)
    {
        ArgumentNullException.ThrowIfNull(model);
        var table = model.FindEntityType(typeof(OutboxMessage))?.GetTableName()
            ?? throw new InvalidOperationException($"The model has no outbox: call modelBuilder.{nameof(ApplyOutbox)}(prefix) in OnModelCreating.");
        if (!table.EndsWith(OutboxMessagesTable, StringComparison.Ordinal))
            throw new InvalidOperationException($"The outbox header table '{table}' was renamed; it must end with '{OutboxMessagesTable}'.");
        return table[..^OutboxMessagesTable.Length];
    }

    private static ModelBuilder MapEvent<TEvent>(ModelBuilder modelBuilder, bool draining)
        where TEvent : IEvent
    {
        var prefix = modelBuilder.Model.FindEntityType(typeof(OutboxMessage)) is null
            ? throw new InvalidOperationException($"Call {nameof(ApplyOutbox)} before mapping event {typeof(TEvent).Name}.")
            : OutboxPrefixOf(modelBuilder.Model);
        var layout = EventLayout.For<TEvent>();
        CheckVersions(modelBuilder.Model, layout, draining, typeof(TEvent));

        foreach (var table in layout.Tables)
        {
            var name = prefix + table.Name;
            modelBuilder.SharedTypeEntity<Dictionary<string, object>>(name, b =>
            {
                b.ToTable(name);
                foreach (var key in table.KeyColumns)
                    b.IndexerProperty(key == EventLayout.MessageIdColumn ? typeof(Guid) : typeof(int), key).ValueGeneratedNever();
                foreach (var column in table.Columns)
                {
                    var property = b.IndexerProperty(column.ClrType, column.Name).IsRequired();
                    if (column.ClrType == typeof(decimal))
                        property.HasConversion(DecimalText); // keeps the scale (1.50 stays 1.50), so the event rebuilt is the event written
                    else if (column.ClrType == typeof(double))
                        property.HasConversion(DoubleBits); // keeps NaN, its payload and -0.0
                    if (table.Kind == EventTableKind.Event && column.Name == EventLayout.AggregateIdField)
                        property.HasAnnotation(NormalizationAnnotations.CopyReason,
                            "The event's AggregateId wire field: a copy of outbox_messages.AggregateId, so the event's row holds every field of the event. The outbox writer writes both from the same event.");
                }

                b.HasKey([.. table.KeyColumns]);
                if (table.Parent is null)
                {
                    b.HasOne(typeof(OutboxMessage)).WithMany().HasForeignKey(EventLayout.MessageIdColumn).OnDelete(DeleteBehavior.Cascade);
                    b.HasAnnotation(EventNameAnnotation, layout.Name);
                    b.HasAnnotation(EventVersionAnnotation, (int)layout.Version);
                    b.HasAnnotation(EventDrainingAnnotation, draining);
                }
                else
                {
                    b.HasOne(prefix + table.Parent.Name).WithMany().HasForeignKey([.. table.Parent.KeyColumns]).OnDelete(DeleteBehavior.Cascade);
                }

                if (table.Columns.Count > 0)
                    b.HasFunctionalDependency([.. table.KeyColumns], [.. table.Columns.Select(c => c.Name)]);
            });
        }

        return modelBuilder;
    }

    /// <summary>One current version per wire name, every draining version older than it, and no version mapped twice.</summary>
    private static void CheckVersions(IMutableModel model, EventLayout layout, bool draining, Type type)
    {
        var mapped = model.GetEntityTypes()
            .Where(e => e.FindAnnotation(EventNameAnnotation)?.Value as string == layout.Name)
            .Select(e => (Version: (int)e.FindAnnotation(EventVersionAnnotation)!.Value!, Draining: (bool)e.FindAnnotation(EventDrainingAnnotation)!.Value!))
            .ToList();
        if (mapped.Any(m => m.Version == layout.Version))
            throw new InvalidOperationException($"Event '{layout.Name}' v{layout.Version} ({type.Name}) is mapped twice.");
        if (!draining && mapped.FirstOrDefault(m => !m.Draining) is { Version: > 0 } current)
            throw new InvalidOperationException($"Event '{layout.Name}' already has v{current.Version} as its current version; map older versions with {nameof(OutboxEventDraining)}.");
        if (draining && mapped.FirstOrDefault(m => !m.Draining) is { Version: > 0 } newer && newer.Version < layout.Version)
            throw new InvalidOperationException($"Event '{layout.Name}' v{layout.Version} ({type.Name}) is newer than the current v{newer.Version}; only older versions drain.");
        if (!draining && mapped.FirstOrDefault(m => m.Draining && m.Version > layout.Version) is { Version: > 0 } older)
            throw new InvalidOperationException($"Event '{layout.Name}' v{older.Version} drains, but the current version is v{layout.Version}; only older versions drain.");
    }
}
