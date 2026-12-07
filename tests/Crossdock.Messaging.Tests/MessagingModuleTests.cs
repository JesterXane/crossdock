using Microsoft.Data.Sqlite;

namespace Crossdock.Messaging.Tests;

public class MessagingModuleTests
{
    [Fact]
    public void The_data_directory_defaults_to_data_messaging_under_the_content_root()
    {
        var root = Path.Combine(Path.GetTempPath(), "content-root");

        Assert.Equal(Path.GetFullPath(Path.Combine(root, "data", "messaging")), MessagingModule.ResolveDataDirectory(null, root));
        Assert.Equal(Path.GetFullPath(Path.Combine(root, "logs")), MessagingModule.ResolveDataDirectory("logs", root));

        var absolute = Path.GetFullPath(Path.Combine(Path.GetTempPath(), "absolute-logs"));
        Assert.Equal(absolute, MessagingModule.ResolveDataDirectory(absolute, root));
    }

    [Theory]
    [InlineData(null, 128L * 1024 * 1024)]
    [InlineData("", 128L * 1024 * 1024)]
    [InlineData("1048576", 1048576L)]
    public void The_cleaner_offset_map_budget_defaults_to_128_MiB(string? configured, long expected) =>
        Assert.Equal(expected, MessagingModule.ResolveCleanerOffsetMapBytes(configured));

    [Theory]
    [InlineData("-1")]
    [InlineData("10")]
    [InlineData("lots")]
    [InlineData("1.5")]
    [InlineData("99999999999999")]
    public void An_invalid_cleaner_offset_map_budget_is_refused(string configured)
    {
        var error = Assert.Throws<InvalidOperationException>(() => MessagingModule.ResolveCleanerOffsetMapBytes(configured));
        Assert.Contains(MessagingModule.CleanerOffsetMapBytesKey, error.Message);
    }

    [Fact]
    public async Task Startup_migrates_the_messaging_tables_and_creates_the_data_directory()
    {
        await using var host = await MessagingTestHost.StartAsync(dataDirectory: "broker-data");

        Assert.Equal(Path.Combine(host.ContentRoot, "broker-data"), host.DataDirectory);
        Assert.True(Directory.Exists(host.DataDirectory));
        Assert.Equal(128L * 1024 * 1024, host.CleanerOffsetMapBytes);

        await using var connection = new SqliteConnection(host.ConnectionString);
        await connection.OpenAsync();
        await using var command = connection.CreateCommand();
        command.CommandText = "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'messaging_%' ORDER BY name";
        var tables = new List<string>();
        await using (var reader = await command.ExecuteReaderAsync())
        {
            while (await reader.ReadAsync())
                tables.Add(reader.GetString(0));
        }

        Assert.Equal(
        [
            "messaging___EFMigrationsHistory", "messaging_binding_exchange_targets", "messaging_binding_header_args",
            "messaging_binding_header_modes", "messaging_binding_queue_targets", "messaging_binding_routing_keys",
            "messaging_binding_weights", "messaging_bindings", "messaging_cancelled_request_skips", "messaging_change_columns", "messaging_change_keys",
            "messaging_change_new_values", "messaging_change_old_values", "messaging_change_sets", "messaging_changes",
            "messaging_cleanup_policies", "messaging_consumer_groups", "messaging_dead_letter_action_codes",
            "messaging_dead_letter_actions", "messaging_dead_letter_discards", "messaging_dead_letter_keys",
            "messaging_dead_letter_queues", "messaging_dead_letter_reason_codes", "messaging_dead_letter_reason_details",
            "messaging_dead_letter_records", "messaging_dead_letter_redrive_origins", "messaging_dead_letter_releases",
            "messaging_dead_letter_supersedes", "messaging_exchange_alternates", "messaging_exchange_types", "messaging_exchanges",
            "messaging_fsync_policies", "messaging_group_action_codes", "messaging_group_actions", "messaging_group_settings",
            "messaging_group_static_members", "messaging_group_subscriptions", "messaging_header_match_modes",
            "messaging_late_replies", "messaging_late_reply_positions", "messaging_late_reply_reasons", "messaging_late_reply_responders",
            "messaging_partition_lineage", "messaging_partition_seals", "messaging_partitions", "messaging_position_codes",
            "messaging_promotions", "messaging_queue_lanes", "messaging_queues", "messaging_redrive_completions", "messaging_redrive_filter_dead_letters",
            "messaging_redrive_filter_keys", "messaging_redrive_filter_partitions", "messaging_redrive_filter_reasons",
            "messaging_redrive_filter_time_ranges", "messaging_redrive_items", "messaging_reply_inboxes", "messaging_request_end_codes",
            "messaging_request_ends", "messaging_request_target_kinds", "messaging_result_sinks", "messaging_rewind_partitions",
            "messaging_rewind_times", "messaging_rewind_waiting_partitions", "messaging_rewinds", "messaging_schedule_action_codes",
            "messaging_schedule_actions", "messaging_schedule_release_failures", "messaging_schedule_target_kinds", "messaging_scheduled_messages",
            "messaging_shadow_comparison_ignored_headers", "messaging_shadow_comparisons", "messaging_shadow_creations",
            "messaging_shadow_groups", "messaging_shadow_removals", "messaging_start_position_partitions",
            "messaging_start_position_times", "messaging_start_positions", "messaging_subscription_retry_policies",
            "messaging_topic_autoscale", "messaging_topic_configs", "messaging_topic_flush_intervals", "messaging_topic_flush_messages",
            "messaging_topic_partition_bounds", "messaging_topic_retention_bytes", "messaging_topic_ttls", "messaging_topics",
            "messaging_unstored_late_replies",
        ], tables);
    }
}
