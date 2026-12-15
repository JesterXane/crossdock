using System.Globalization;
using Crossdock.Infrastructure.ChangeLog;
using Crossdock.Infrastructure.Keys;
using Crossdock.Infrastructure.Normalization;
using Crossdock.Messaging.Data.Entities;
using Crossdock.Messaging.Exchanges;
using Crossdock.Messaging.Groups.Priority;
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

    /// <summary>Saves, after <see cref="CheckLateReplyCopies"/>.</summary>
    public override int SaveChanges(bool acceptAllChangesOnSuccess)
    {
        var (copies, parents) = LateReplyPairs();
        List<Guid> copyIds = [.. copies.Keys], parentIds = [.. parents.Keys];
        CheckLateReplyCopies(copies, parents,
            copyIds.Count == 0 ? [] : [.. LateReplies.AsNoTracking().Where(r => copyIds.Contains(r.Id))],
            parentIds.Count == 0 ? [] : [.. UnstoredLateReplies.AsNoTracking().Where(u => parentIds.Contains(u.LateReplyId))]);
        return base.SaveChanges(acceptAllChangesOnSuccess);
    }

    /// <summary>Saves, after <see cref="CheckLateReplyCopies"/>.</summary>
    public override async Task<int> SaveChangesAsync(bool acceptAllChangesOnSuccess, CancellationToken cancellationToken = default)
    {
        var (copies, parents) = LateReplyPairs();
        List<Guid> copyIds = [.. copies.Keys], parentIds = [.. parents.Keys];
        var storedParents = copyIds.Count == 0 ? [] : await LateReplies.AsNoTracking().Where(r => copyIds.Contains(r.Id)).ToListAsync(cancellationToken);
        var storedCopies = parentIds.Count == 0 ? [] : await UnstoredLateReplies.AsNoTracking().Where(u => parentIds.Contains(u.LateReplyId)).ToListAsync(cancellationToken);
        CheckLateReplyCopies(copies, parents, storedParents, storedCopies);
        return await base.SaveChangesAsync(acceptAllChangesOnSuccess, cancellationToken);
    }

    /// <summary>The unstored late replies and the late replies this save adds or changes, by late reply id.</summary>
    private (Dictionary<Guid, UnstoredLateReply> Copies, Dictionary<Guid, LateReply> Parents) LateReplyPairs()
    {
        ChangeTracker.DetectChanges();
        var copies = ChangeTracker.Entries<UnstoredLateReply>().Where(e => e.State is EntityState.Added or EntityState.Modified).ToDictionary(e => e.Entity.LateReplyId, e => e.Entity);
        var parents = ChangeTracker.Entries<LateReply>().Where(e => e.State is EntityState.Added or EntityState.Modified).ToDictionary(e => e.Entity.Id, e => e.Entity);
        return (copies, parents);
    }

    /// <summary>
    /// The consistency check of messaging_unstored_late_replies, in application code (rule 6): its CorrelationId and
    /// ReasonCode are copies of its messaging_late_replies row's, and a save that would make them differ is refused.
    /// <paramref name="storedParents"/> and <paramref name="storedCopies"/> are the saved rows of the other side.
    /// </summary>
    internal static void CheckLateReplyCopies(
        IReadOnlyDictionary<Guid, UnstoredLateReply> copies, IReadOnlyDictionary<Guid, LateReply> parents,
        IReadOnlyList<LateReply> storedParents, IReadOnlyList<UnstoredLateReply> storedCopies)
    {
        var allParents = storedParents.ToDictionary(p => p.Id);
        foreach (var (id, parent) in parents)
            allParents[id] = parent;
        var allCopies = storedCopies.ToDictionary(c => c.LateReplyId);
        foreach (var (id, copy) in copies)
            allCopies[id] = copy;
        foreach (var id in copies.Keys.Concat(parents.Keys).Distinct())
        {
            if (allCopies.TryGetValue(id, out var copy) && allParents.TryGetValue(id, out var parent)
                && (copy.CorrelationId != parent.CorrelationId || !string.Equals(copy.ReasonCode, parent.ReasonCode, StringComparison.Ordinal)))
            {
                throw new InvalidOperationException(
                    $"Unstored late reply {id} copies correlation id {copy.CorrelationId} and reason {copy.ReasonCode}, but its late reply has "
                    + $"{parent.CorrelationId} and {parent.ReasonCode}: the copies must equal it.");
            }
        }
    }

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
    public DbSet<SubscriptionRetryPolicy> SubscriptionRetryPolicies => Set<SubscriptionRetryPolicy>();
    public DbSet<DeadLetterQueue> DeadLetterQueues => Set<DeadLetterQueue>();
    public DbSet<DeadLetterActionCode> DeadLetterActionCodes => Set<DeadLetterActionCode>();
    public DbSet<DeadLetterReasonCode> DeadLetterReasonCodes => Set<DeadLetterReasonCode>();
    public DbSet<DeadLetterAction> DeadLetterActions => Set<DeadLetterAction>();
    public DbSet<DeadLetterRecord> DeadLetterRecords => Set<DeadLetterRecord>();
    public DbSet<DeadLetterReasonDetail> DeadLetterReasonDetails => Set<DeadLetterReasonDetail>();
    public DbSet<DeadLetterKey> DeadLetterKeys => Set<DeadLetterKey>();
    public DbSet<DeadLetterRedriveOrigin> DeadLetterRedriveOrigins => Set<DeadLetterRedriveOrigin>();
    public DbSet<RedriveFilterKey> RedriveFilterKeys => Set<RedriveFilterKey>();
    public DbSet<RedriveFilterTimeRange> RedriveFilterTimeRanges => Set<RedriveFilterTimeRange>();
    public DbSet<RedriveFilterReason> RedriveFilterReasons => Set<RedriveFilterReason>();
    public DbSet<RedriveFilterPartition> RedriveFilterPartitions => Set<RedriveFilterPartition>();
    public DbSet<RedriveFilterDeadLetter> RedriveFilterDeadLetters => Set<RedriveFilterDeadLetter>();
    public DbSet<RedriveItem> RedriveItems => Set<RedriveItem>();
    public DbSet<RedriveCompletion> RedriveCompletions => Set<RedriveCompletion>();
    public DbSet<DeadLetterRelease> DeadLetterReleases => Set<DeadLetterRelease>();
    public DbSet<DeadLetterDiscard> DeadLetterDiscards => Set<DeadLetterDiscard>();
    public DbSet<DeadLetterSupersede> DeadLetterSupersedes => Set<DeadLetterSupersede>();
    public DbSet<GroupActionCode> GroupActionCodes => Set<GroupActionCode>();
    public DbSet<PositionCode> PositionCodes => Set<PositionCode>();
    public DbSet<GroupAction> GroupActions => Set<GroupAction>();
    public DbSet<Rewind> Rewinds => Set<Rewind>();
    public DbSet<RewindTime> RewindTimes => Set<RewindTime>();
    public DbSet<RewindPartition> RewindPartitions => Set<RewindPartition>();
    public DbSet<RewindWaitingPartition> RewindWaitingPartitions => Set<RewindWaitingPartition>();
    public DbSet<StartPosition> StartPositions => Set<StartPosition>();
    public DbSet<StartPositionTime> StartPositionTimes => Set<StartPositionTime>();
    public DbSet<StartPositionPartition> StartPositionPartitions => Set<StartPositionPartition>();
    public DbSet<ShadowGroup> ShadowGroups => Set<ShadowGroup>();
    public DbSet<ResultSink> ResultSinks => Set<ResultSink>();
    public DbSet<ShadowCreation> ShadowCreations => Set<ShadowCreation>();
    public DbSet<ShadowRemoval> ShadowRemovals => Set<ShadowRemoval>();
    public DbSet<ShadowComparisonRun> ShadowComparisons => Set<ShadowComparisonRun>();
    public DbSet<ShadowComparisonIgnoredHeader> ShadowComparisonIgnoredHeaders => Set<ShadowComparisonIgnoredHeader>();
    public DbSet<Promotion> Promotions => Set<Promotion>();
    public DbSet<TopicTtl> TopicTtls => Set<TopicTtl>();
    public DbSet<QueueLanes> QueueLanes => Set<QueueLanes>();
    public DbSet<ScheduleActionCode> ScheduleActionCodes => Set<ScheduleActionCode>();
    public DbSet<ScheduleTargetKind> ScheduleTargetKinds => Set<ScheduleTargetKind>();
    public DbSet<ScheduleAction> ScheduleActions => Set<ScheduleAction>();
    public DbSet<ScheduledMessage> ScheduledMessages => Set<ScheduledMessage>();
    public DbSet<ScheduleReleaseFailure> ScheduleReleaseFailures => Set<ScheduleReleaseFailure>();
    public DbSet<ReplyInboxRow> ReplyInboxes => Set<ReplyInboxRow>();
    public DbSet<RequestEndCode> RequestEndCodes => Set<RequestEndCode>();
    public DbSet<RequestTargetKind> RequestTargetKinds => Set<RequestTargetKind>();
    public DbSet<RequestEnd> RequestEnds => Set<RequestEnd>();
    public DbSet<LateReplyReason> LateReplyReasons => Set<LateReplyReason>();
    public DbSet<LateReply> LateReplies => Set<LateReply>();
    public DbSet<LateReplyResponder> LateReplyResponders => Set<LateReplyResponder>();
    public DbSet<LateReplyPosition> LateReplyPositions => Set<LateReplyPosition>();
    public DbSet<UnstoredLateReply> UnstoredLateReplies => Set<UnstoredLateReply>();
    public DbSet<CancelledRequestSkip> CancelledRequestSkips => Set<CancelledRequestSkip>();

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
        ConfigureScheduling(modelBuilder);
        ConfigureRequestReply(modelBuilder);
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

        modelBuilder.Entity<SubscriptionRetryPolicy>(b =>
        {
            b.ToTable(Prefix + "subscription_retry_policies", t =>
            {
                t.HasCheckConstraint(
                    "CK_messaging_subscription_retry_policies_MaxAttempts", $"\"MaxAttempts\" >= 1 AND \"MaxAttempts\" <= {Groups.Retries.RetryPolicy.MaxMaxAttempts}");
                t.HasCheckConstraint("CK_messaging_subscription_retry_policies_InitialBackoffMs", "\"InitialBackoffMs\" >= 0");
                t.HasCheckConstraint(
                    "CK_messaging_subscription_retry_policies_BackoffMultiplier",
                    string.Create(CultureInfo.InvariantCulture, $"\"BackoffMultiplier\" >= {Groups.Retries.RetryPolicy.MinMultiplier} AND \"BackoffMultiplier\" <= {Groups.Retries.RetryPolicy.MaxMultiplier}"));
                t.HasCheckConstraint(
                    "CK_messaging_subscription_retry_policies_MaxBackoffMs",
                    $"\"MaxBackoffMs\" >= \"InitialBackoffMs\" AND \"MaxBackoffMs\" <= {Groups.Retries.RetryPolicy.MaxBackoffLimitMs}");
            });
            b.HasKey(e => new { e.GroupId, e.TopicId });
            b.HasOne<GroupSubscription>().WithOne()
                .HasForeignKey<SubscriptionRetryPolicy>(e => new { e.GroupId, e.TopicId })
                .OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.TopicId);
            b.HasFunctionalDependency(e => new { e.GroupId, e.TopicId }, e => new { e.MaxAttempts, e.InitialBackoffMs, e.BackoffMultiplier, e.MaxBackoffMs });
            b.HasQueryPath("by-subscription", e => new { e.GroupId, e.TopicId });
            b.HasQueryPath("by-group", e => e.GroupId);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        ConfigureDeadLetters(modelBuilder);
        ConfigureReplay(modelBuilder);
    }

    /// <summary>
    /// Dead letters (MSG 5): each subscription's dead-letter queue, and the audit of every action on dead letters (a
    /// supertype row per action, a subtype table per action's details, the redrive filters and items in their own tables).
    /// </summary>
    private static void ConfigureDeadLetters(ModelBuilder modelBuilder)
    {
        modelBuilder.Entity<DeadLetterQueue>(b =>
        {
            b.ToTable(Prefix + "dead_letter_queues");
            b.HasKey(e => new { e.GroupId, e.SourceTopicId });
            b.HasOne<ConsumerGroup>().WithMany().HasForeignKey(e => e.GroupId).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<Topic>().WithOne().HasForeignKey<DeadLetterQueue>(e => e.DlqTopicId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.DlqTopicId).IsUnique();
            b.HasFunctionalDependency(e => new { e.GroupId, e.SourceTopicId }, e => e.DlqTopicId);
            b.HasFunctionalDependency(e => e.DlqTopicId, e => new { e.GroupId, e.SourceTopicId });
            b.HasQueryPath("by-subscription", e => new { e.GroupId, e.SourceTopicId });
            b.HasQueryPath("by-group", e => e.GroupId);
            b.HasQueryPath("by-dlq-topic", e => e.DlqTopicId);
        });

        modelBuilder.Entity<DeadLetterActionCode>(b =>
        {
            b.ToTable(Prefix + "dead_letter_action_codes");
            b.HasKey(e => e.Code);
            b.Property(e => e.Code).HasMaxLength(32);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasQueryPath("by-code", e => e.Code);
            b.HasData(
                new DeadLetterActionCode { Code = DeadLetterCodes.DeadLettered, Name = "Given up on after its attempts and stored in the dead-letter queue" },
                new DeadLetterActionCode { Code = DeadLetterCodes.Redriven, Name = "Dead letters sent back to their subscription" },
                new DeadLetterActionCode { Code = DeadLetterCodes.RedriveCompleted, Name = "A redriven dead letter was processed and acked" },
                new DeadLetterActionCode { Code = DeadLetterCodes.Released, Name = "A parked key released: its dead letter is skipped" },
                new DeadLetterActionCode { Code = DeadLetterCodes.Discarded, Name = "A dead letter discarded" },
                new DeadLetterActionCode { Code = DeadLetterCodes.Superseded, Name = "A rewind delivers the letter's message again: resolved without processing" });
        });

        modelBuilder.Entity<DeadLetterReasonCode>(b =>
        {
            b.ToTable(Prefix + "dead_letter_reason_codes");
            b.HasKey(e => e.Code);
            b.Property(e => e.Code).HasMaxLength(32);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasQueryPath("by-code", e => e.Code);
            b.HasData(
                new DeadLetterReasonCode { Code = DeadLetterCodes.Nack, Name = "The member nacked it" },
                new DeadLetterReasonCode { Code = DeadLetterCodes.VisibilityTimeout, Name = "Its lease expired before it was acked" },
                new DeadLetterReasonCode { Code = DeadLetterCodes.Expired, Name = "Its time to live ran out before it was delivered" });
        });

        modelBuilder.Entity<DeadLetterAction>(b =>
        {
            b.ToTable(Prefix + "dead_letter_actions");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.Actor).HasMaxLength(256);
            b.HasOne<ConsumerGroup>().WithMany().HasForeignKey(e => e.GroupId).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<DeadLetterActionCode>().WithMany().HasForeignKey(e => e.ActionCode).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => new { e.GroupId, e.TopicId });
            b.HasIndex(e => e.TopicId);
            b.HasIndex(e => e.ActionCode);
            b.HasFunctionalDependency(e => e.Id, e => new { e.GroupId, e.TopicId, e.ActionCode, e.Actor, e.At });
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-group", e => e.GroupId);
            b.HasQueryPath("by-subscription", e => new { e.GroupId, e.TopicId });
        });

        modelBuilder.Entity<DeadLetterRecord>(b =>
        {
            b.ToTable(Prefix + "dead_letter_records", t =>
            {
                t.HasCheckConstraint("CK_messaging_dead_letter_records_SourceOffset", "\"SourceOffset\" >= 0");
                t.HasCheckConstraint("CK_messaging_dead_letter_records_DlqOffset", "\"DlqOffset\" >= 0");
                t.HasCheckConstraint("CK_messaging_dead_letter_records_Attempts", "\"Attempts\" >= 1");
            });
            b.HasKey(e => e.ActionId);
            b.HasOne<DeadLetterAction>().WithOne().HasForeignKey<DeadLetterRecord>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<DeadLetterReasonCode>().WithMany().HasForeignKey(e => e.ReasonCode).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.DeadLetterId).IsUnique();
            b.HasIndex(e => new { e.DlqPartitionId, e.DlqOffset }).IsUnique();
            b.HasIndex(e => e.ReasonCode);
            b.HasBusinessKey(e => e.DeadLetterId);
            b.HasFunctionalDependency(
                e => e.ActionId,
                e => new { e.DeadLetterId, e.SourcePartitionId, e.SourceOffset, e.DlqPartitionId, e.DlqOffset, e.ReasonCode, e.Attempts, e.DeadLetteredAt });
            b.HasFunctionalDependency(e => e.DeadLetterId, e => e.ActionId);
            b.HasFunctionalDependency(e => new { e.DlqPartitionId, e.DlqOffset }, e => e.ActionId);
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-dead-letter-id", e => e.DeadLetterId);
            b.HasQueryPath("by-dlq-position", e => new { e.DlqPartitionId, e.DlqOffset });
        });

        modelBuilder.Entity<DeadLetterReasonDetail>(b =>
        {
            b.ToTable(Prefix + "dead_letter_reason_details");
            b.HasKey(e => e.ActionId);
            b.HasOne<DeadLetterRecord>().WithOne().HasForeignKey<DeadLetterReasonDetail>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.ActionId, e => e.Detail);
            b.HasQueryPath("by-action", e => e.ActionId);
        });

        modelBuilder.Entity<DeadLetterKey>(b =>
        {
            b.ToTable(Prefix + "dead_letter_keys");
            b.HasKey(e => e.ActionId);
            b.HasOne<DeadLetterRecord>().WithOne().HasForeignKey<DeadLetterKey>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.ActionId, e => e.Key);
            b.HasQueryPath("by-action", e => e.ActionId);
        });

        modelBuilder.Entity<DeadLetterRedriveOrigin>(b =>
        {
            b.ToTable(Prefix + "dead_letter_redrive_origins");
            b.HasKey(e => e.ActionId);
            b.HasOne<DeadLetterRecord>().WithOne().HasForeignKey<DeadLetterRedriveOrigin>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<DeadLetterAction>().WithMany().HasForeignKey(e => e.RedriveActionId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.RedriveActionId);
            b.HasFunctionalDependency(e => e.ActionId, e => e.RedriveActionId);
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-redrive", e => e.RedriveActionId);
        });

        modelBuilder.Entity<RedriveFilterKey>(b =>
        {
            // All-key table: no non-key columns, so no functional dependency to declare beyond the key itself.
            b.ToTable(Prefix + "redrive_filter_keys");
            b.HasKey(e => new { e.RedriveActionId, e.Key });
            b.HasOne<DeadLetterAction>().WithMany().HasForeignKey(e => e.RedriveActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasQueryPath("by-redrive", e => e.RedriveActionId);
        });

        modelBuilder.Entity<RedriveFilterTimeRange>(b =>
        {
            b.ToTable(Prefix + "redrive_filter_time_ranges", t =>
                t.HasCheckConstraint("CK_messaging_redrive_filter_time_ranges_Range", "\"FromUtc\" < \"ToUtc\""));
            b.HasKey(e => e.RedriveActionId);
            b.HasOne<DeadLetterAction>().WithOne().HasForeignKey<RedriveFilterTimeRange>(e => e.RedriveActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.RedriveActionId, e => new { e.FromUtc, e.ToUtc });
            b.HasQueryPath("by-redrive", e => e.RedriveActionId);
        });

        modelBuilder.Entity<RedriveFilterReason>(b =>
        {
            b.ToTable(Prefix + "redrive_filter_reasons");
            b.HasKey(e => e.RedriveActionId);
            b.Property(e => e.Text).HasMaxLength(Groups.DeadLetters.DeadLetterLimits.MaxReasonFilterLength);
            b.HasOne<DeadLetterAction>().WithOne().HasForeignKey<RedriveFilterReason>(e => e.RedriveActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.RedriveActionId, e => e.Text);
            b.HasQueryPath("by-redrive", e => e.RedriveActionId);
        });

        modelBuilder.Entity<RedriveFilterPartition>(b =>
        {
            // All-key table: no non-key columns, so no functional dependency to declare beyond the key itself.
            b.ToTable(Prefix + "redrive_filter_partitions");
            b.HasKey(e => new { e.RedriveActionId, e.SourcePartitionId });
            b.HasOne<DeadLetterAction>().WithMany().HasForeignKey(e => e.RedriveActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasQueryPath("by-redrive", e => e.RedriveActionId);
        });

        modelBuilder.Entity<RedriveFilterDeadLetter>(b =>
        {
            // All-key table: no non-key columns, so no functional dependency to declare beyond the key itself.
            b.ToTable(Prefix + "redrive_filter_dead_letters");
            b.HasKey(e => new { e.RedriveActionId, e.DeadLetterActionId });
            b.HasOne<DeadLetterAction>().WithMany().HasForeignKey(e => e.RedriveActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<DeadLetterRecord>().WithMany().HasForeignKey(e => e.DeadLetterActionId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.DeadLetterActionId);
            b.HasQueryPath("by-redrive", e => e.RedriveActionId);
            b.HasQueryPath("by-dead-letter", e => e.DeadLetterActionId);
        });

        modelBuilder.Entity<RedriveItem>(b =>
        {
            // All-key table: no non-key columns, so no functional dependency to declare beyond the key itself.
            b.ToTable(Prefix + "redrive_items");
            b.HasKey(e => new { e.RedriveActionId, e.DeadLetterActionId });
            b.HasOne<DeadLetterAction>().WithMany().HasForeignKey(e => e.RedriveActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<DeadLetterRecord>().WithMany().HasForeignKey(e => e.DeadLetterActionId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.DeadLetterActionId);
            b.HasQueryPath("by-redrive", e => e.RedriveActionId);
            b.HasQueryPath("by-dead-letter", e => e.DeadLetterActionId);
        });

        modelBuilder.Entity<RedriveCompletion>(b =>
        {
            b.ToTable(Prefix + "redrive_completions");
            b.HasKey(e => e.ActionId);
            b.HasOne<DeadLetterAction>().WithOne().HasForeignKey<RedriveCompletion>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<DeadLetterAction>().WithMany().HasForeignKey(e => e.RedriveActionId).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<DeadLetterRecord>().WithOne().HasForeignKey<RedriveCompletion>(e => e.DeadLetterActionId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.RedriveActionId);
            b.HasIndex(e => e.DeadLetterActionId).IsUnique();
            b.HasFunctionalDependency(e => e.ActionId, e => new { e.RedriveActionId, e.DeadLetterActionId });
            b.HasFunctionalDependency(e => e.DeadLetterActionId, e => e.ActionId);
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-redrive", e => e.RedriveActionId);
            b.HasQueryPath("by-dead-letter", e => e.DeadLetterActionId);
        });

        modelBuilder.Entity<DeadLetterRelease>(b =>
        {
            b.ToTable(Prefix + "dead_letter_releases");
            b.HasKey(e => e.ActionId);
            b.HasOne<DeadLetterAction>().WithOne().HasForeignKey<DeadLetterRelease>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<DeadLetterRecord>().WithMany().HasForeignKey(e => e.DeadLetterActionId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.DeadLetterActionId);
            b.HasFunctionalDependency(e => e.ActionId, e => e.DeadLetterActionId);
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-dead-letter", e => e.DeadLetterActionId);
        });

        modelBuilder.Entity<DeadLetterDiscard>(b =>
        {
            b.ToTable(Prefix + "dead_letter_discards");
            b.HasKey(e => e.ActionId);
            b.HasOne<DeadLetterAction>().WithOne().HasForeignKey<DeadLetterDiscard>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<DeadLetterRecord>().WithOne().HasForeignKey<DeadLetterDiscard>(e => e.DeadLetterActionId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.DeadLetterActionId).IsUnique();
            b.HasFunctionalDependency(e => e.ActionId, e => e.DeadLetterActionId);
            b.HasFunctionalDependency(e => e.DeadLetterActionId, e => e.ActionId);
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-dead-letter", e => e.DeadLetterActionId);
        });
    }

    /// <summary>
    /// Replay and shadows (MSG 6): the shadow link and result sinks, and the audit of rewinds, start positions and shadow
    /// actions (a supertype row per action, a subtype table per action's details). The audit's group and topic ids are not
    /// foreign keys: it outlives a deleted topic and a live group retired by a promotion.
    /// </summary>
    private static void ConfigureReplay(ModelBuilder modelBuilder)
    {
        modelBuilder.Entity<DeadLetterSupersede>(b =>
        {
            b.ToTable(Prefix + "dead_letter_supersedes");
            b.HasKey(e => e.ActionId);
            b.HasOne<DeadLetterAction>().WithOne().HasForeignKey<DeadLetterSupersede>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<DeadLetterRecord>().WithOne().HasForeignKey<DeadLetterSupersede>(e => e.DeadLetterActionId).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<Rewind>().WithMany().HasForeignKey(e => e.RewindActionId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.DeadLetterActionId).IsUnique();
            b.HasIndex(e => e.RewindActionId);
            b.HasFunctionalDependency(e => e.ActionId, e => new { e.DeadLetterActionId, e.RewindActionId });
            b.HasFunctionalDependency(e => e.DeadLetterActionId, e => e.ActionId);
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-dead-letter", e => e.DeadLetterActionId);
            b.HasQueryPath("by-rewind", e => e.RewindActionId);
        });

        modelBuilder.Entity<GroupActionCode>(b =>
        {
            b.ToTable(Prefix + "group_action_codes");
            b.HasKey(e => e.Code);
            b.Property(e => e.Code).HasMaxLength(32);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasQueryPath("by-code", e => e.Code);
            b.HasData(
                new GroupActionCode { Code = ReplayCodes.Rewound, Name = "A group was rewound in a topic it reads" },
                new GroupActionCode { Code = ReplayCodes.StartPosition, Name = "A group started reading a topic at a position" },
                new GroupActionCode { Code = ReplayCodes.ShadowCreated, Name = "A shadow group was created for a live group" },
                new GroupActionCode { Code = ReplayCodes.ShadowRemoved, Name = "A shadow group was removed without promotion" },
                new GroupActionCode { Code = ReplayCodes.ShadowCompared, Name = "A shadow's results were compared with the live group's" },
                new GroupActionCode { Code = ReplayCodes.Promoted, Name = "A shadow group took over its live group" });
        });

        modelBuilder.Entity<PositionCode>(b =>
        {
            b.ToTable(Prefix + "position_codes");
            b.HasKey(e => e.Code);
            b.Property(e => e.Code).HasMaxLength(32);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasQueryPath("by-code", e => e.Code);
            b.HasData(
                new PositionCode { Code = ReplayCodes.Offsets, Name = "Given offsets in given partitions" },
                new PositionCode { Code = ReplayCodes.Earliest, Name = "Every partition's log start" },
                new PositionCode { Code = ReplayCodes.Latest, Name = "Every partition's log end" },
                new PositionCode { Code = ReplayCodes.Time, Name = "The first offset stamped at or after a time" });
        });

        modelBuilder.Entity<GroupAction>(b =>
        {
            b.ToTable(Prefix + "group_actions");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.Actor).HasMaxLength(256);
            b.HasOne<GroupActionCode>().WithMany().HasForeignKey(e => e.ActionCode).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.GroupId);
            b.HasIndex(e => e.ActionCode);
            b.HasFunctionalDependency(e => e.Id, e => new { e.GroupId, e.ActionCode, e.Actor, e.At });
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-group", e => e.GroupId);
        });

        modelBuilder.Entity<Rewind>(b =>
        {
            b.ToTable(Prefix + "rewinds");
            b.HasKey(e => e.ActionId);
            b.HasOne<GroupAction>().WithOne().HasForeignKey<Rewind>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<PositionCode>().WithMany().HasForeignKey(e => e.TargetCode).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.TopicId);
            b.HasIndex(e => e.TargetCode);
            b.HasFunctionalDependency(e => e.ActionId, e => new { e.TopicId, e.TargetCode });
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<RewindTime>(b =>
        {
            b.ToTable(Prefix + "rewind_times");
            b.HasKey(e => e.ActionId);
            b.HasOne<Rewind>().WithOne().HasForeignKey<RewindTime>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.ActionId, e => e.AtUtc);
            b.HasQueryPath("by-action", e => e.ActionId);
        });

        modelBuilder.Entity<RewindPartition>(b =>
        {
            b.ToTable(Prefix + "rewind_partitions", t =>
            {
                t.HasCheckConstraint("CK_messaging_rewind_partitions_FromCommitted", "\"FromCommitted\" >= 0");
                t.HasCheckConstraint("CK_messaging_rewind_partitions_ToOffset", "\"ToOffset\" >= 0");
                t.HasCheckConstraint("CK_messaging_rewind_partitions_Counts", "\"StragglersSkipped\" >= 0 AND \"RetriesCleared\" >= 0 AND \"ParksCleared\" >= 0");
            });
            b.HasKey(e => new { e.ActionId, e.PartitionId });
            b.HasOne<Rewind>().WithMany().HasForeignKey(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.PartitionId);
            b.HasFunctionalDependency(
                e => new { e.ActionId, e.PartitionId }, e => new { e.FromCommitted, e.ToOffset, e.StragglersSkipped, e.RetriesCleared, e.ParksCleared });
            b.HasQueryPath("by-rewind", e => e.ActionId);
            b.HasQueryPath("by-partition", e => e.PartitionId);
        });

        modelBuilder.Entity<RewindWaitingPartition>(b =>
        {
            // All-key table: no non-key columns, so no functional dependency to declare beyond the key itself.
            b.ToTable(Prefix + "rewind_waiting_partitions");
            b.HasKey(e => new { e.ActionId, e.PartitionId });
            b.HasOne<Rewind>().WithMany().HasForeignKey(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasQueryPath("by-rewind", e => e.ActionId);
        });

        modelBuilder.Entity<StartPosition>(b =>
        {
            b.ToTable(Prefix + "start_positions", t =>
                t.HasCheckConstraint("CK_messaging_start_positions_PositionCode", $"\"PositionCode\" <> '{ReplayCodes.Offsets}'"));
            b.HasKey(e => e.ActionId);
            b.HasOne<GroupAction>().WithOne().HasForeignKey<StartPosition>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<PositionCode>().WithMany().HasForeignKey(e => e.PositionCode).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.TopicId);
            b.HasIndex(e => e.PositionCode);
            b.HasFunctionalDependency(e => e.ActionId, e => new { e.TopicId, e.PositionCode });
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<StartPositionTime>(b =>
        {
            b.ToTable(Prefix + "start_position_times");
            b.HasKey(e => e.ActionId);
            b.HasOne<StartPosition>().WithOne().HasForeignKey<StartPositionTime>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.ActionId, e => e.AtUtc);
            b.HasQueryPath("by-action", e => e.ActionId);
        });

        modelBuilder.Entity<StartPositionPartition>(b =>
        {
            b.ToTable(Prefix + "start_position_partitions", t =>
                t.HasCheckConstraint("CK_messaging_start_position_partitions_Offset", "\"Offset\" >= 0"));
            b.HasKey(e => new { e.ActionId, e.PartitionId });
            b.HasOne<StartPosition>().WithMany().HasForeignKey(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.PartitionId);
            b.HasFunctionalDependency(e => new { e.ActionId, e.PartitionId }, e => e.Offset);
            b.HasQueryPath("by-start", e => e.ActionId);
            b.HasQueryPath("by-partition", e => e.PartitionId);
        });

        modelBuilder.Entity<ShadowGroup>(b =>
        {
            b.ToTable(Prefix + "shadow_groups", t =>
                t.HasCheckConstraint("CK_messaging_shadow_groups_NotItself", "\"ShadowGroupId\" <> \"LiveGroupId\""));
            b.HasKey(e => e.ShadowGroupId);
            b.HasOne<ConsumerGroup>().WithOne().HasForeignKey<ShadowGroup>(e => e.ShadowGroupId).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<ConsumerGroup>().WithMany().HasForeignKey(e => e.LiveGroupId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.LiveGroupId);
            b.HasFunctionalDependency(e => e.ShadowGroupId, e => e.LiveGroupId);
            b.HasQueryPath("by-shadow", e => e.ShadowGroupId);
            b.HasQueryPath("by-live", e => e.LiveGroupId);
        });

        modelBuilder.Entity<ResultSink>(b =>
        {
            b.ToTable(Prefix + "result_sinks");
            b.HasKey(e => e.GroupId);
            b.HasOne<ConsumerGroup>().WithOne().HasForeignKey<ResultSink>(e => e.GroupId).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<Topic>().WithOne().HasForeignKey<ResultSink>(e => e.TopicId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.TopicId).IsUnique();
            b.HasFunctionalDependency(e => e.GroupId, e => e.TopicId);
            b.HasFunctionalDependency(e => e.TopicId, e => e.GroupId);
            b.HasQueryPath("by-group", e => e.GroupId);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<ShadowCreation>(b =>
        {
            b.ToTable(Prefix + "shadow_creations");
            b.HasKey(e => e.ActionId);
            b.HasOne<GroupAction>().WithOne().HasForeignKey<ShadowCreation>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.ShadowGroupId);
            b.HasFunctionalDependency(e => e.ActionId, e => new { e.ShadowGroupId, e.LiveGroupId });
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-shadow", e => e.ShadowGroupId);
        });

        modelBuilder.Entity<ShadowRemoval>(b =>
        {
            b.ToTable(Prefix + "shadow_removals");
            b.HasKey(e => e.ActionId);
            b.HasOne<GroupAction>().WithOne().HasForeignKey<ShadowRemoval>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.ShadowGroupId);
            b.HasFunctionalDependency(e => e.ActionId, e => new { e.ShadowGroupId, e.LiveGroupId });
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-shadow", e => e.ShadowGroupId);
        });

        modelBuilder.Entity<ShadowComparisonRun>(b =>
        {
            b.ToTable(Prefix + "shadow_comparisons", t =>
                t.HasCheckConstraint(
                    "CK_messaging_shadow_comparisons_Counts",
                    "\"Matches\" >= 0 AND \"Mismatches\" >= 0 AND \"Missing\" >= 0 AND \"Extra\" >= 0 AND \"Duplicates\" >= 0"));
            b.HasKey(e => e.ActionId);
            b.HasOne<GroupAction>().WithOne().HasForeignKey<ShadowComparisonRun>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.ShadowGroupId);
            b.HasFunctionalDependency(
                e => e.ActionId,
                e => new
                {
                    e.ShadowGroupId, e.LiveGroupId, e.Matches, e.Mismatches, e.Missing, e.Extra, e.Duplicates,
                    e.LatencyMinMs, e.LatencyMedianMs, e.LatencyP95Ms, e.LatencyMaxMs,
                });
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-shadow", e => e.ShadowGroupId);
        });

        modelBuilder.Entity<ShadowComparisonIgnoredHeader>(b =>
        {
            // All-key table: no non-key columns, so no functional dependency to declare beyond the key itself.
            b.ToTable(Prefix + "shadow_comparison_ignored_headers");
            b.HasKey(e => new { e.ActionId, e.HeaderName });
            b.Property(e => e.HeaderName).HasMaxLength(Groups.Shadows.ShadowLimits.MaxHeaderNameLength);
            b.HasOne<ShadowComparisonRun>().WithMany().HasForeignKey(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasQueryPath("by-comparison", e => e.ActionId);
        });

        modelBuilder.Entity<Promotion>(b =>
        {
            b.ToTable(Prefix + "promotions", t =>
            {
                t.HasCheckConstraint("CK_messaging_promotions_DrainTimeoutMs", "\"DrainTimeoutMs\" >= 0");
                t.HasCheckConstraint("CK_messaging_promotions_LeasesRevoked", "\"LeasesRevoked\" >= 0");
            });
            b.HasKey(e => e.ActionId);
            b.HasOne<GroupAction>().WithOne().HasForeignKey<Promotion>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => e.ShadowGroupId);
            b.HasIndex(e => e.RetiredLiveGroupId);
            b.HasFunctionalDependency(e => e.ActionId, e => new { e.ShadowGroupId, e.RetiredLiveGroupId, e.DrainTimeoutMs, e.LeasesRevoked });
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-shadow", e => e.ShadowGroupId);
            b.HasQueryPath("by-retired-live", e => e.RetiredLiveGroupId);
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

    /// <summary>
    /// MSG 7: time to live (topics and queues), priority lanes (queues) and the scheduled-message audit. The audit is a
    /// supertype (one row per action, at most one per code and schedule id) with a subtype for the SCHEDULED details and one
    /// for a release that failed.
    /// </summary>
    private static void ConfigureScheduling(ModelBuilder modelBuilder)
    {
        modelBuilder.Entity<TopicTtl>(b =>
        {
            b.ToTable(Prefix + "topic_ttls", t => t.HasCheckConstraint("CK_messaging_topic_ttls_TtlMs", "\"TtlMs\" > 0"));
            b.HasKey(e => e.TopicId);
            b.HasOne<Topic>().WithOne().HasForeignKey<TopicTtl>(e => e.TopicId).OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(e => e.TopicId, e => e.TtlMs);
            b.HasQueryPath("by-topic", e => e.TopicId);
        });

        modelBuilder.Entity<QueueLanes>(b =>
        {
            b.ToTable(Prefix + "queue_lanes", t => t.HasCheckConstraint(
                "CK_messaging_queue_lanes_Weights",
                $"\"HighWeight\" BETWEEN 1 AND {LaneWeights.MaxWeight} AND \"NormalWeight\" BETWEEN 1 AND {LaneWeights.MaxWeight} AND \"LowWeight\" BETWEEN 1 AND {LaneWeights.MaxWeight}"));
            b.HasKey(e => e.QueueId);
            b.HasOne<Queue>().WithOne().HasForeignKey<QueueLanes>(e => e.QueueId).OnDelete(DeleteBehavior.Restrict);
            b.HasFunctionalDependency(e => e.QueueId, e => new { e.HighWeight, e.NormalWeight, e.LowWeight });
            b.HasQueryPath("by-queue", e => e.QueueId);
        });

        modelBuilder.Entity<ScheduleActionCode>(b =>
        {
            b.ToTable(Prefix + "schedule_action_codes");
            b.HasKey(e => e.Code);
            b.Property(e => e.Code).HasMaxLength(32);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasQueryPath("by-code", e => e.Code);
            b.HasData(
                new ScheduleActionCode { Code = ScheduleCodes.Scheduled, Name = "A message was scheduled for later delivery" },
                new ScheduleActionCode { Code = ScheduleCodes.Released, Name = "A scheduled message was due and was published to its target" },
                new ScheduleActionCode { Code = ScheduleCodes.Cancelled, Name = "A scheduled message was cancelled before it was due" });
        });

        modelBuilder.Entity<ScheduleTargetKind>(b =>
        {
            b.ToTable(Prefix + "schedule_target_kinds");
            b.HasKey(e => e.Code);
            b.Property(e => e.Code).HasMaxLength(32);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasQueryPath("by-code", e => e.Code);
            b.HasData(
                new ScheduleTargetKind { Code = ScheduleCodes.Topic, Name = "A topic" },
                new ScheduleTargetKind { Code = ScheduleCodes.Queue, Name = "A queue (through the default exchange)" },
                new ScheduleTargetKind { Code = ScheduleCodes.Exchange, Name = "An exchange, routed with the bindings that exist when it is due" });
        });

        modelBuilder.Entity<ScheduleAction>(b =>
        {
            b.ToTable(Prefix + "schedule_actions");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.Actor).HasMaxLength(256);
            b.HasOne<ScheduleActionCode>().WithMany().HasForeignKey(e => e.ActionCode).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => new { e.ScheduleId, e.ActionCode }).IsUnique();
            b.HasIndex(e => e.ActionCode);
            b.HasBusinessKey(e => new { e.ScheduleId, e.ActionCode });
            b.HasFunctionalDependency(e => e.Id, e => new { e.ScheduleId, e.ActionCode, e.Actor, e.At });
            b.HasFunctionalDependency(e => new { e.ScheduleId, e.ActionCode }, e => e.Id);
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-schedule", e => e.ScheduleId);
        });

        modelBuilder.Entity<ScheduledMessage>(b =>
        {
            b.ToTable(Prefix + "scheduled_messages", t => t.HasCheckConstraint("CK_messaging_scheduled_messages_DelayOffset", "\"DelayOffset\" >= 0"));
            b.HasKey(e => e.ActionId);
            b.HasOne<ScheduleAction>().WithOne().HasForeignKey<ScheduledMessage>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasOne<ScheduleTargetKind>().WithMany().HasForeignKey(e => e.TargetKindCode).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => new { e.TargetKindCode, e.TargetId });
            b.HasIndex(e => new { e.DelayPartitionId, e.DelayOffset }).IsUnique();
            b.HasFunctionalDependency(e => e.ActionId, e => new { e.TargetKindCode, e.TargetId, e.DueAt, e.DelayPartitionId, e.DelayOffset });
            b.HasFunctionalDependency(e => new { e.DelayPartitionId, e.DelayOffset }, e => e.ActionId);
            b.HasQueryPath("by-action", e => e.ActionId);
            b.HasQueryPath("by-target", e => new { e.TargetKindCode, e.TargetId });
            b.HasQueryPath("by-delay-position", e => new { e.DelayPartitionId, e.DelayOffset });
        });

        modelBuilder.Entity<ScheduleReleaseFailure>(b =>
        {
            b.ToTable(Prefix + "schedule_release_failures");
            b.HasKey(e => e.ActionId);
            b.Property(e => e.Reason).HasMaxLength(1024);
            b.HasOne<ScheduleAction>().WithOne().HasForeignKey<ScheduleReleaseFailure>(e => e.ActionId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.ActionId, e => e.Reason);
            b.HasQueryPath("by-action", e => e.ActionId);
        });
    }

    /// <summary>
    /// Request/reply (MSG 8): the requester instances' reply inboxes, and the audit of the exceptions only: requests that timed
    /// out or were cancelled, replies that reached no caller, and cancelled requests a consumer group skipped.
    /// </summary>
    private static void ConfigureRequestReply(ModelBuilder modelBuilder)
    {
        modelBuilder.Entity<ReplyInboxRow>(b =>
        {
            b.ToTable(Prefix + "reply_inboxes");
            b.HasKey(e => e.Id);
            b.Property(e => e.InstanceId).HasMaxLength(RequestReply.RequestReplyOptions.MaxInstanceIdLength);
            b.HasOne<Topic>().WithOne().HasForeignKey<ReplyInboxRow>(e => e.TopicId).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.TopicId).IsUnique();
            b.HasIndex(e => e.InstanceId).IsUnique();
            b.HasBusinessKey(e => e.InstanceId);
            b.HasFunctionalDependency(e => e.Id, e => new { e.TopicId, e.InstanceId, e.CreatedAt });
            b.HasFunctionalDependency(e => e.TopicId, e => e.Id);
            b.HasFunctionalDependency(e => e.InstanceId, e => e.Id);
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-topic", e => e.TopicId);
            b.HasQueryPath("by-instance", e => e.InstanceId);
        });

        modelBuilder.Entity<RequestEndCode>(b =>
        {
            b.ToTable(Prefix + "request_end_codes");
            b.HasKey(e => e.Code);
            b.Property(e => e.Code).HasMaxLength(32);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasQueryPath("by-code", e => e.Code);
            b.HasData(
                new RequestEndCode { Code = RequestCodes.TimedOut, Name = "No reply arrived before the request's timeout" },
                new RequestEndCode { Code = RequestCodes.Cancelled, Name = "The request was cancelled before a reply arrived" });
        });

        modelBuilder.Entity<RequestTargetKind>(b =>
        {
            b.ToTable(Prefix + "request_target_kinds");
            b.HasKey(e => e.Code);
            b.Property(e => e.Code).HasMaxLength(32);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasQueryPath("by-code", e => e.Code);
            b.HasData(
                new RequestTargetKind { Code = RequestCodes.Topic, Name = "A topic" },
                new RequestTargetKind { Code = RequestCodes.Queue, Name = "A queue (through the default exchange)" },
                new RequestTargetKind { Code = RequestCodes.Exchange, Name = "An exchange, routed by its bindings" });
        });

        modelBuilder.Entity<RequestEnd>(b =>
        {
            b.ToTable(Prefix + "request_ends", t => t.HasCheckConstraint("CK_messaging_request_ends_TimeoutMs", "\"TimeoutMs\" > 0"));
            b.HasKey(e => e.CorrelationId);
            b.Property(e => e.Actor).HasMaxLength(256);
            b.HasOne<RequestEndCode>().WithMany().HasForeignKey(e => e.EndCode).OnDelete(DeleteBehavior.Restrict);
            b.HasOne<RequestTargetKind>().WithMany().HasForeignKey(e => e.TargetKindCode).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.EndCode);
            b.HasIndex(e => new { e.TargetKindCode, e.TargetId });
            b.HasIndex(e => e.InboxId);
            b.HasFunctionalDependency(e => e.CorrelationId, e => new { e.EndCode, e.Actor, e.At, e.InboxId, e.TargetKindCode, e.TargetId, e.TimeoutMs });
            b.HasQueryPath("by-correlation", e => e.CorrelationId);
            b.HasQueryPath("by-inbox", e => e.InboxId);
            b.HasQueryPath("by-target", e => new { e.TargetKindCode, e.TargetId });
        });

        modelBuilder.Entity<LateReplyReason>(b =>
        {
            b.ToTable(Prefix + "late_reply_reasons");
            b.HasKey(e => e.Code);
            b.Property(e => e.Code).HasMaxLength(32);
            b.HasFunctionalDependency(e => e.Code, e => e.Name);
            b.HasQueryPath("by-code", e => e.Code);
            b.HasData(
                new LateReplyReason { Code = RequestCodes.TimedOut, Name = "The reply came after its caller had timed out" },
                new LateReplyReason { Code = RequestCodes.Cancelled, Name = "The reply came after its caller had cancelled the request" },
                new LateReplyReason { Code = RequestCodes.Duplicate, Name = "A second reply to a request that already had one (a retried request answered twice)" },
                new LateReplyReason { Code = RequestCodes.Unmatched, Name = "No caller waited for the reply, and none had ended within the keep window" },
                new LateReplyReason { Code = RequestCodes.InboxExpired, Name = "The reply's inbox expired before the reply was read" });
        });

        modelBuilder.Entity<LateReply>(b =>
        {
            b.ToTable(Prefix + "late_replies");
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.Actor).HasMaxLength(256);
            b.HasOne<LateReplyReason>().WithMany().HasForeignKey(e => e.ReasonCode).OnDelete(DeleteBehavior.Restrict);
            b.HasIndex(e => e.ReasonCode);
            b.HasIndex(e => e.CorrelationId);
            b.HasIndex(e => e.InboxId);
            b.HasFunctionalDependency(e => e.Id, e => new { e.CorrelationId, e.ReasonCode, e.Actor, e.At, e.InboxId });
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-correlation", e => e.CorrelationId);
            b.HasQueryPath("by-inbox", e => e.InboxId);
        });

        modelBuilder.Entity<LateReplyResponder>(b =>
        {
            b.ToTable(Prefix + "late_reply_responders");
            b.HasKey(e => e.LateReplyId);
            b.Property(e => e.RepliedBy).HasMaxLength(256);
            b.HasOne<LateReply>().WithOne().HasForeignKey<LateReplyResponder>(e => e.LateReplyId).OnDelete(DeleteBehavior.Cascade);
            b.HasFunctionalDependency(e => e.LateReplyId, e => e.RepliedBy);
            b.HasQueryPath("by-late-reply", e => e.LateReplyId);
        });

        modelBuilder.Entity<LateReplyPosition>(b =>
        {
            b.ToTable(Prefix + "late_reply_positions", t => t.HasCheckConstraint("CK_messaging_late_reply_positions_InboxOffset", "\"InboxOffset\" >= 0"));
            b.HasKey(e => e.LateReplyId);
            b.HasOne<LateReply>().WithOne().HasForeignKey<LateReplyPosition>(e => e.LateReplyId).OnDelete(DeleteBehavior.Cascade);
            b.HasIndex(e => new { e.InboxPartitionId, e.InboxOffset }).IsUnique();
            b.HasBusinessKey(e => new { e.InboxPartitionId, e.InboxOffset });
            b.HasFunctionalDependency(e => e.LateReplyId, e => new { e.InboxPartitionId, e.InboxOffset });
            b.HasFunctionalDependency(e => new { e.InboxPartitionId, e.InboxOffset }, e => e.LateReplyId);
            b.HasQueryPath("by-late-reply", e => e.LateReplyId);
            b.HasQueryPath("by-inbox-position", e => new { e.InboxPartitionId, e.InboxOffset });
        });

        modelBuilder.Entity<UnstoredLateReply>(b =>
        {
            b.ToTable(Prefix + "unstored_late_replies");
            b.HasKey(e => e.LateReplyId);
            b.HasOne<LateReply>().WithOne().HasForeignKey<UnstoredLateReply>(e => e.LateReplyId).OnDelete(DeleteBehavior.Cascade);
            b.Property(e => e.CorrelationId).IsCopiedBecause(
                "A copy of messaging_late_replies.CorrelationId of the same LateReplyId, so one unique index covers the natural key "
                + "(CorrelationId, ReasonCode, RepliedBy) of a reply that was never stored; MessagingDbContext refuses a save where it differs.");
            b.Property(e => e.ReasonCode).HasMaxLength(32).IsCopiedBecause(
                "A copy of messaging_late_replies.ReasonCode of the same LateReplyId, for the same unique index; MessagingDbContext "
                + "refuses a save where it differs.");
            b.Property(e => e.RepliedBy).HasMaxLength(256);
            b.HasIndex(e => new { e.CorrelationId, e.ReasonCode, e.RepliedBy }).IsUnique();
            b.HasBusinessKey(e => new { e.CorrelationId, e.ReasonCode, e.RepliedBy });
            b.HasFunctionalDependency(e => e.LateReplyId, e => new { e.CorrelationId, e.ReasonCode, e.RepliedBy });
            b.HasFunctionalDependency(e => new { e.CorrelationId, e.ReasonCode, e.RepliedBy }, e => e.LateReplyId);
            b.HasQueryPath("by-late-reply", e => e.LateReplyId);
            b.HasQueryPath("by-natural-key", e => new { e.CorrelationId, e.ReasonCode, e.RepliedBy });
        });

        modelBuilder.Entity<CancelledRequestSkip>(b =>
        {
            b.ToTable(Prefix + "cancelled_request_skips", t => t.HasCheckConstraint("CK_messaging_cancelled_request_skips_Offset", "\"Offset\" >= 0"));
            b.HasKey(e => e.Id);
            b.Property(e => e.Id).HasUuidV7Generation();
            b.Property(e => e.Actor).HasMaxLength(256);
            b.HasIndex(e => new { e.GroupId, e.PartitionId, e.Offset }).IsUnique();
            b.HasIndex(e => e.CorrelationId);
            b.HasBusinessKey(e => new { e.GroupId, e.PartitionId, e.Offset });
            b.HasFunctionalDependency(e => e.Id, e => new { e.CorrelationId, e.GroupId, e.PartitionId, e.Offset, e.Actor, e.At });
            b.HasFunctionalDependency(e => new { e.GroupId, e.PartitionId, e.Offset }, e => e.Id);
            b.HasQueryPath("by-id", e => e.Id);
            b.HasQueryPath("by-position", e => new { e.GroupId, e.PartitionId, e.Offset });
            b.HasQueryPath("by-correlation", e => e.CorrelationId);
            b.HasQueryPath("by-group", e => e.GroupId);
        });
    }
}
