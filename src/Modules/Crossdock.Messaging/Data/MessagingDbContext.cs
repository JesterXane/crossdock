using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Infrastructure.Keys;
using Crossdock.Infrastructure.Normalization;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Storage;
using Crossdock.Messaging.Topics;
using Microsoft.EntityFrameworkCore;

namespace Crossdock.Messaging.Data;

/// <summary>
/// The Messaging module's database: broker metadata (topics, their log configuration, partitions and lineage; exchanges,
/// queues and bindings; consumer groups, their settings, subscriptions and static members). Every table is prefixed
/// messaging_, every table is in BCNF (functional dependencies declared below, checked by the global normalization test),
/// and no column is nullable. The segment logs are files, not tables, and are not change-logged; these tables are.
/// </summary>
internal sealed class MessagingDbContext(DbContextOptions<MessagingDbContext> options) : ChangeLoggedDbContext(options)
{
    public const string Prefix = "messaging_";
    public const string MigrationsHistoryTable = "messaging___EFMigrationsHistory";

    public override string TablePrefix => Prefix;

    public DbSet<CleanupPolicyDefinition> CleanupPolicies => Set<CleanupPolicyDefinition>();
    public DbSet<FsyncPolicyDefinition> FsyncPolicies => Set<FsyncPolicyDefinition>();
    public DbSet<Topic> Topics => Set<Topic>();
    public DbSet<TopicConfig> TopicConfigs => Set<TopicConfig>();
    public DbSet<TopicRetentionBytes> TopicRetentionBytes => Set<TopicRetentionBytes>();
    public DbSet<TopicFlushMessages> TopicFlushMessages => Set<TopicFlushMessages>();
    public DbSet<TopicFlushInterval> TopicFlushIntervals => Set<TopicFlushInterval>();
    public DbSet<TopicPartitionBounds> TopicPartitionBounds => Set<TopicPartitionBounds>();
    public DbSet<TopicAutoscale> TopicAutoscales => Set<TopicAutoscale>();
    public DbSet<Partition> Partitions => Set<Partition>();
    public DbSet<PartitionSeal> PartitionSeals => Set<PartitionSeal>();
    public DbSet<PartitionLineage> PartitionLineage => Set<PartitionLineage>();
    public DbSet<ExchangeTypeDefinition> ExchangeTypes => Set<ExchangeTypeDefinition>();
    public DbSet<HeaderMatchModeDefinition> HeaderMatchModes => Set<HeaderMatchModeDefinition>();
    public DbSet<Exchange> Exchanges => Set<Exchange>();
    public DbSet<ExchangeAlternate> ExchangeAlternates => Set<ExchangeAlternate>();
    public DbSet<Queue> Queues => Set<Queue>();
    public DbSet<Binding> Bindings => Set<Binding>();
    public DbSet<BindingQueueTarget> BindingQueueTargets => Set<BindingQueueTarget>();
    public DbSet<BindingExchangeTarget> BindingExchangeTargets => Set<BindingExchangeTarget>();
    public DbSet<BindingRoutingKey> BindingRoutingKeys => Set<BindingRoutingKey>();
    public DbSet<BindingHeaderMode> BindingHeaderModes => Set<BindingHeaderMode>();
    public DbSet<BindingHeaderArg> BindingHeaderArgs => Set<BindingHeaderArg>();
    public DbSet<BindingWeight> BindingWeights => Set<BindingWeight>();
    public DbSet<ConsumerGroup> ConsumerGroups => Set<ConsumerGroup>();
    public DbSet<GroupSettings> GroupSettings => Set<GroupSettings>();
    public DbSet<GroupSubscription> GroupSubscriptions => Set<GroupSubscription>();
    public DbSet<GroupStaticMember> GroupStaticMembers => Set<GroupStaticMember>();

    protected override void OnModelCreating(ModelBuilder modelBuilder)
    {
        base.OnModelCreating(modelBuilder);

        modelBuilder.Entity<CleanupPolicyDefinition>(b =>
        {
            b.ToTable(Prefix + "cleanup_policies");
            b.HasKey(e => e.Code);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasData(
                new CleanupPolicyDefinition { Code = PolicyCodes.Delete, Name = "Delete segments past retention" },
                new CleanupPolicyDefinition { Code = PolicyCodes.Compact, Name = "Compact: keep the latest record per key" },
                new CleanupPolicyDefinition { Code = PolicyCodes.DeleteAndCompact, Name = "Compact, and delete segments past retention" });
        });

        modelBuilder.Entity<FsyncPolicyDefinition>(b =>
        {
            b.ToTable(Prefix + "fsync_policies");
            b.HasKey(e => e.Code);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasData(
                new FsyncPolicyDefinition { Code = PolicyCodes.FsyncOperatingSystem, Name = "Left to the operating system" },
                new FsyncPolicyDefinition { Code = PolicyCodes.FsyncOnAcknowledgement, Name = "Fsync before acknowledgement" },
                new FsyncPolicyDefinition { Code = PolicyCodes.FsyncPeriodic, Name = "Fsync every N messages or N milliseconds, whichever comes first" });
        });

        modelBuilder.Entity<Topic>(b =>
        {
            b.ToTable(Prefix + "topics");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.Name).HasMaxLength(TopicNames.MaxLength);
            b.HasIndex(e => e.Name).IsUnique();
            b.HasBusinessKey(e => e.Name);
            b.HasFunctionalDependency(e => e.Id, e => e.Name);
            b.HasFunctionalDependency(e => e.Name, e => e.Id);
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-name", e => e.Name);
        });

        modelBuilder.Entity<TopicConfig>(b =>
        {
            b.ToTable(Prefix + "topic_configs", t =>
            {
                t.HasCheckConstraint("CK_messaging_topic_configs_SegmentBytes", $"\"SegmentBytes\" >= {LogConfig.MinSegmentBytes}");
                t.HasCheckConstraint("CK_messaging_topic_configs_SegmentMs", "\"SegmentMs\" > 0");
                t.HasCheckConstraint("CK_messaging_topic_configs_IndexIntervalBytes", "\"IndexIntervalBytes\" >= 0");
                t.HasCheckConstraint("CK_messaging_topic_configs_RetentionMs", "\"RetentionMs\" > 0");
                t.HasCheckConstraint("CK_messaging_topic_configs_DeleteRetentionMs", "\"DeleteRetentionMs\" >= 0");
                t.HasCheckConstraint(
                    "CK_messaging_topic_configs_MinCleanableDirtyRatio", "\"MinCleanableDirtyRatio\" >= 0 AND \"MinCleanableDirtyRatio\" <= 1");
            });
            b.HasKey(e => e.TopicId);
            b.HasOne<Topic>().WithOne().HasForeignKey<TopicConfig>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<CleanupPolicyDefinition>().WithMany().HasForeignKey(e => e.CleanupPolicyCode).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<FsyncPolicyDefinition>().WithMany().HasForeignKey(e => e.FsyncPolicyCode).OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(
                e => e.TopicId,
                e => new
                {
                    e.SegmentBytes, e.SegmentMs, e.IndexIntervalBytes, e.RetentionMs, e.CleanupPolicyCode, e.DeleteRetentionMs,
                    e.MinCleanableDirtyRatio, e.FsyncPolicyCode,
                });
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<TopicRetentionBytes>(b =>
        {
            b.ToTable(Prefix + "topic_retention_bytes", t =>
                t.HasCheckConstraint("CK_messaging_topic_retention_bytes_RetentionBytes", "\"RetentionBytes\" > 0"));
            b.HasKey(e => e.TopicId);
            b.HasOne<TopicConfig>().WithOne().HasForeignKey<TopicRetentionBytes>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.TopicId, e => e.RetentionBytes);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<TopicFlushMessages>(b =>
        {
            b.ToTable(Prefix + "topic_flush_messages", t =>
                t.HasCheckConstraint("CK_messaging_topic_flush_messages_Messages", "\"Messages\" > 0"));
            b.HasKey(e => e.TopicId);
            b.HasOne<TopicConfig>().WithOne().HasForeignKey<TopicFlushMessages>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.TopicId, e => e.Messages);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<TopicFlushInterval>(b =>
        {
            b.ToTable(Prefix + "topic_flush_intervals", t =>
                t.HasCheckConstraint("CK_messaging_topic_flush_intervals_IntervalMs", "\"IntervalMs\" > 0"));
            b.HasKey(e => e.TopicId);
            b.HasOne<TopicConfig>().WithOne().HasForeignKey<TopicFlushInterval>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.TopicId, e => e.IntervalMs);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<TopicPartitionBounds>(b =>
        {
            b.ToTable(Prefix + "topic_partition_bounds", t =>
            {
                t.HasCheckConstraint("CK_messaging_topic_partition_bounds_MinActive", "\"MinActive\" >= 1");
                t.HasCheckConstraint("CK_messaging_topic_partition_bounds_MaxActive", "\"MaxActive\" >= \"MinActive\"");
            });
            b.HasKey(e => e.TopicId);
            b.HasOne<Topic>().WithOne().HasForeignKey<TopicPartitionBounds>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.TopicId, e => new { e.MinActive, e.MaxActive });
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<TopicAutoscale>(b =>
        {
            b.ToTable(Prefix + "topic_autoscale", t =>
            {
                t.HasCheckConstraint("CK_messaging_topic_autoscale_WindowMs", $"\"WindowMs\" >= 1000 AND \"WindowMs\" <= {AutoscaleSettings.MaxWindowMs}");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_SplitBytesPerSecond", "\"SplitBytesPerSecond\" > 0");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_SplitMessagesPerSecond", "\"SplitMessagesPerSecond\" > 0");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_SplitSustainMs", "\"SplitSustainMs\" >= 0");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_MergeLoadRatio", "\"MergeLoadRatio\" > 0 AND \"MergeLoadRatio\" < 1");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_MergeSustainMs", "\"MergeSustainMs\" >= 0");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_CooldownMs", "\"CooldownMs\" >= 0");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_HotKeyRatio", "\"HotKeyRatio\" > 0 AND \"HotKeyRatio\" <= 1");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_MinSideRatio", "\"MinSideRatio\" >= 0 AND \"MinSideRatio\" <= 0.5");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_MultiWayLoadFactor", "\"MultiWayLoadFactor\" >= 1");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_MaxSplitWays", $"\"MaxSplitWays\" >= 2 AND \"MaxSplitWays\" <= {TopicCommands.MaxSplitWays}");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_KeySampleSize", "\"KeySampleSize\" >= 1");
                t.HasCheckConstraint("CK_messaging_topic_autoscale_SplitLagGrowthPerSecond", "\"SplitLagGrowthPerSecond\" > 0");
            });
            b.HasKey(e => e.TopicId);
            b.HasOne<Topic>().WithOne().HasForeignKey<TopicAutoscale>(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(
                e => e.TopicId,
                e => new
                {
                    e.WindowMs, e.SplitBytesPerSecond, e.SplitMessagesPerSecond, e.SplitSustainMs, e.MergeLoadRatio, e.MergeSustainMs,
                    e.CooldownMs, e.HotKeyRatio, e.MinSideRatio, e.MultiWayLoadFactor, e.MaxSplitWays, e.KeySampleSize,
                    e.SplitLagGrowthPerSecond,
                });
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<Partition>(b =>
        {
            // Stored with the sign bit flipped, so the stored longs order like the unsigned hashes and the check holds.
            b.ToTable(Prefix + "partitions", t =>
                t.HasCheckConstraint("CK_messaging_partitions_HashRange", "\"HashStart\" <= \"HashEnd\""));
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.HashStart).HasConversion(v => OrderedHash.ToStored(v), v => OrderedHash.FromStored(v));
            b.Property(e => e.HashEnd).HasConversion(v => OrderedHash.ToStored(v), v => OrderedHash.FromStored(v));
            b.HasOne<Topic>().WithMany().HasForeignKey(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.TopicId);
            b.HasFunctionalDependency(e => e.Id, e => new { e.TopicId, e.HashStart, e.HashEnd, e.CreatedAt });
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<PartitionSeal>(b =>
        {
            b.ToTable(Prefix + "partition_seals", t =>
                t.HasCheckConstraint("CK_messaging_partition_seals_EndOffset", "\"EndOffset\" >= 0"));
            b.HasKey(e => e.PartitionId);
            b.HasOne<Partition>().WithOne().HasForeignKey<PartitionSeal>(e => e.PartitionId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.PartitionId, e => new { e.SealedAt, e.EndOffset });
            b.HasQueryPath("by-partition", e => e.PartitionId);
        });

        modelBuilder.Entity<PartitionLineage>(b =>
        {
            // All-key table: no non-key columns, so no functional dependency to declare beyond the key itself.
            b.ToTable(Prefix + "partition_lineage");
            b.HasKey(e => new { e.ChildId, e.ParentId });
            b.HasOne<Partition>().WithMany().HasForeignKey(e => e.ChildId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<Partition>().WithMany().HasForeignKey(e => e.ParentId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.ParentId);
            b.HasQueryPath("by-child", e => e.ChildId);
            b.HasQueryPath("by-parent", e => e.ParentId);
        });

        ConfigureExchanges(modelBuilder);
        ConfigureGroups(modelBuilder);
    }

    /// <summary>
    /// Consumer groups (MSG 4): the group, its settings (one row per group), the topics it reads and its static members.
    /// Live membership and assignments are in memory; committed offsets and acks are records of <c>__consumer_offsets</c>.
    /// </summary>
    private static void ConfigureGroups(ModelBuilder modelBuilder)
    {
        modelBuilder.Entity<ConsumerGroup>(b =>
        {
            b.ToTable(Prefix + "consumer_groups");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.Name).HasMaxLength(Groups.GroupNames.MaxLength);
            b.HasIndex(e => e.Name).IsUnique();
            b.HasBusinessKey(e => e.Name);
            b.HasFunctionalDependency(e => e.Id, e => new { e.Name, e.CreatedAt });
            b.HasFunctionalDependency(e => e.Name, e => e.Id);
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-name", e => e.Name);
        });

        modelBuilder.Entity<GroupSettings>(b =>
        {
            b.ToTable(Prefix + "group_settings", t =>
            {
                t.HasCheckConstraint("CK_messaging_group_settings_SessionTimeoutMs", "\"SessionTimeoutMs\" > 0");
                t.HasCheckConstraint("CK_messaging_group_settings_VisibilityTimeoutMs", "\"VisibilityTimeoutMs\" > 0");
                t.HasCheckConstraint("CK_messaging_group_settings_MaxKeysInFlight", "\"MaxKeysInFlight\" >= 1");
            });
            b.HasKey(e => e.GroupId);
            b.HasOne<ConsumerGroup>().WithOne().HasForeignKey<GroupSettings>(e => e.GroupId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.GroupId, e => new { e.SessionTimeoutMs, e.VisibilityTimeoutMs, e.MaxKeysInFlight });
            b.HasQueryPath("by-group", e => e.GroupId);
        });

        modelBuilder.Entity<GroupSubscription>(b =>
        {
            // All-key table: no non-key columns, so no functional dependency to declare beyond the key itself.
            b.ToTable(Prefix + "group_subscriptions");
            b.HasKey(e => new { e.GroupId, e.TopicId });
            b.HasOne<ConsumerGroup>().WithMany().HasForeignKey(e => e.GroupId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<Topic>().WithMany().HasForeignKey(e => e.TopicId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.TopicId);
            b.HasQueryPath("by-group", e => e.GroupId);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<GroupStaticMember>(b =>
        {
            // All-key table: no non-key columns, so no functional dependency to declare beyond the key itself.
            b.ToTable(Prefix + "group_static_members");
            b.HasKey(e => new { e.GroupId, e.InstanceId });
            b.Property(e => e.InstanceId).HasMaxLength(Groups.GroupNames.MaxLength);
            b.HasOne<ConsumerGroup>().WithMany().HasForeignKey(e => e.GroupId).OnDelete(DeleteBehavior.Cascade);
            b.HasQueryPath("by-group", e => e.GroupId);
        });
    }

    /// <summary>
    /// Exchanges, queues and bindings (MSG 3). A binding is a supertype row with exactly one destination subtype (queue or
    /// exchange) and the rule subtypes its exchange type needs; both rules, and "no duplicate binding", are enforced by the
    /// commands in C# because a binding's identity spans several tables (rule 6 bans triggers).
    /// </summary>
    private static void ConfigureExchanges(ModelBuilder modelBuilder)
    {
        modelBuilder.Entity<ExchangeTypeDefinition>(b =>
        {
            // All-key reference table: the code is the whole row.
            b.ToTable(Prefix + "exchange_types");
            b.HasKey(e => e.Code);
            b.Property(e => e.Code).HasMaxLength(32);
            b.HasQueryPath("by-code", e => e.Code);
            b.HasData(
                new ExchangeTypeDefinition { Code = ExchangeCodes.Direct },
                new ExchangeTypeDefinition { Code = ExchangeCodes.Topic },
                new ExchangeTypeDefinition { Code = ExchangeCodes.Headers },
                new ExchangeTypeDefinition { Code = ExchangeCodes.Fanout },
                new ExchangeTypeDefinition { Code = ExchangeCodes.ConsistentHash });
        });

        modelBuilder.Entity<HeaderMatchModeDefinition>(b =>
        {
            b.ToTable(Prefix + "header_match_modes");
            b.HasKey(e => e.Code);
            b.Property(e => e.Code).HasMaxLength(32);
            b.HasQueryPath("by-code", e => e.Code);
            b.HasData(
                new HeaderMatchModeDefinition { Code = ExchangeCodes.All },
                new HeaderMatchModeDefinition { Code = ExchangeCodes.Any },
                new HeaderMatchModeDefinition { Code = ExchangeCodes.AllWithX },
                new HeaderMatchModeDefinition { Code = ExchangeCodes.AnyWithX });
        });

        modelBuilder.Entity<Exchange>(b =>
        {
            b.ToTable(Prefix + "exchanges");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.Name).HasMaxLength(ExchangeNames.MaxExchangeLength);
            b.HasIndex(e => e.Name).IsUnique();
            b.HasIndex(e => e.TypeCode);
            b.HasIndex(e => e.ExchangeTopicId).IsUnique();
            b.HasOne<ExchangeTypeDefinition>().WithMany().HasForeignKey(e => e.TypeCode).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<Topic>().WithOne().HasForeignKey<Exchange>(e => e.ExchangeTopicId).OnDelete(DeleteBehavior.Restrict);
            b.HasBusinessKey(e => e.Name);
            b.HasFunctionalDependency(e => e.Id, e => new { e.Name, e.TypeCode, e.CreatedAt, e.ExchangeTopicId });
            b.HasFunctionalDependency(e => e.Name, e => e.Id);
            b.HasFunctionalDependency(e => e.ExchangeTopicId, e => e.Id);
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-name", e => e.Name);
            b.HasQueryPath("by-topic", e => e.ExchangeTopicId);
        });

        modelBuilder.Entity<ExchangeAlternate>(b =>
        {
            b.ToTable(Prefix + "exchange_alternates");
            b.HasKey(e => e.ExchangeId);
            b.HasOne<Exchange>().WithOne().HasForeignKey<ExchangeAlternate>(e => e.ExchangeId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<Exchange>().WithMany().HasForeignKey(e => e.AlternateExchangeId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.AlternateExchangeId);
            b.HasFunctionalDependency(e => e.ExchangeId, e => e.AlternateExchangeId);
            b.HasQueryPath("by-exchange", e => e.ExchangeId);
            b.HasQueryPath("by-alternate", e => e.AlternateExchangeId);
        });

        modelBuilder.Entity<Queue>(b =>
        {
            b.ToTable(Prefix + "queues");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.Name).HasMaxLength(ExchangeNames.MaxQueueLength);
            b.HasIndex(e => e.Name).IsUnique();
            b.HasIndex(e => e.TopicId).IsUnique();
            b.HasOne<Topic>().WithOne().HasForeignKey<Queue>(e => e.TopicId).OnDelete(DeleteBehavior.Restrict);
            b.HasBusinessKey(e => e.Name);
            b.HasFunctionalDependency(e => e.Id, e => new { e.Name, e.TopicId });
            b.HasFunctionalDependency(e => e.Name, e => e.Id);
            b.HasFunctionalDependency(e => e.TopicId, e => e.Id);
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-name", e => e.Name);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<Binding>(b =>
        {
            b.ToTable(Prefix + "bindings");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.HasOne<Exchange>().WithMany().HasForeignKey(e => e.ExchangeId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.ExchangeId);
            b.HasFunctionalDependency(e => e.Id, e => new { e.ExchangeId, e.CreatedAt });
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-exchange", e => e.ExchangeId);
        });

        modelBuilder.Entity<BindingQueueTarget>(b =>
        {
            b.ToTable(Prefix + "binding_queue_targets");
            b.HasKey(e => e.BindingId);
            b.HasOne<Binding>().WithOne().HasForeignKey<BindingQueueTarget>(e => e.BindingId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<Queue>().WithMany().HasForeignKey(e => e.QueueId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.QueueId);
            b.HasFunctionalDependency(e => e.BindingId, e => e.QueueId);
            b.HasQueryPath("by-binding", e => e.BindingId);
            b.HasQueryPath("by-queue", e => e.QueueId);
        });

        modelBuilder.Entity<BindingExchangeTarget>(b =>
        {
            b.ToTable(Prefix + "binding_exchange_targets");
            b.HasKey(e => e.BindingId);
            b.HasOne<Binding>().WithOne().HasForeignKey<BindingExchangeTarget>(e => e.BindingId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<Exchange>().WithMany().HasForeignKey(e => e.DestinationExchangeId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.DestinationExchangeId);
            b.HasFunctionalDependency(e => e.BindingId, e => e.DestinationExchangeId);
            b.HasQueryPath("by-binding", e => e.BindingId);
            b.HasQueryPath("by-destination", e => e.DestinationExchangeId);
        });

        modelBuilder.Entity<BindingRoutingKey>(b =>
        {
            b.ToTable(Prefix + "binding_routing_keys");
            b.HasKey(e => e.BindingId);
            b.Property(e => e.Pattern).HasMaxLength(ExchangeNames.MaxRoutingKeyBytes);
            b.HasOne<Binding>().WithOne().HasForeignKey<BindingRoutingKey>(e => e.BindingId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.BindingId, e => e.Pattern);
            b.HasQueryPath("by-binding", e => e.BindingId);
        });

        modelBuilder.Entity<BindingHeaderMode>(b =>
        {
            b.ToTable(Prefix + "binding_header_modes");
            b.HasKey(e => e.BindingId);
            b.HasOne<Binding>().WithOne().HasForeignKey<BindingHeaderMode>(e => e.BindingId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<HeaderMatchModeDefinition>().WithMany().HasForeignKey(e => e.ModeCode).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.ModeCode);
            b.HasFunctionalDependency(e => e.BindingId, e => e.ModeCode);
            b.HasQueryPath("by-binding", e => e.BindingId);
        });

        modelBuilder.Entity<BindingHeaderArg>(b =>
        {
            b.ToTable(Prefix + "binding_header_args");
            b.HasKey(e => new { e.BindingId, e.Name });
            b.HasOne<BindingHeaderMode>().WithMany().HasForeignKey(e => e.BindingId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => new { e.BindingId, e.Name }, e => e.Value);
            b.HasQueryPath("by-binding", e => e.BindingId);
        });

        modelBuilder.Entity<BindingWeight>(b =>
        {
            b.ToTable(Prefix + "binding_weights", t =>
                t.HasCheckConstraint("CK_messaging_binding_weights_Weight", $"\"Weight\" >= 1 AND \"Weight\" <= {ExchangeNames.MaxWeight}"));
            b.HasKey(e => e.BindingId);
            b.HasOne<Binding>().WithOne().HasForeignKey<BindingWeight>(e => e.BindingId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.BindingId, e => e.Weight);
            b.HasQueryPath("by-binding", e => e.BindingId);
        });
    }
}