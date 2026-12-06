using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

#pragma warning disable CA1814 // Prefer jagged arrays over multidimensional

namespace Crossdock.Messaging.Data.Migrations
{
    /// <inheritdoc />
    public partial class MessagingFoundation : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.CreateTable(
                name: "messaging_change_sets",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    Actor = table.Column<string>(type: "TEXT", nullable: false),
                    OccurredAtUtc = table.Column<DateTime>(type: "TEXT", nullable: false),
                    CorrelationId = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_change_sets", x => x.Id);
                });

            migrationBuilder.CreateTable(
                name: "messaging_cleanup_policies",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_cleanup_policies", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_fsync_policies",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_fsync_policies", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_topics",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", maxLength: 249, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_topics", x => x.Id);
                });

            migrationBuilder.CreateTable(
                name: "messaging_changes",
                columns: table => new
                {
                    ChangeSetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Seq = table.Column<int>(type: "INTEGER", nullable: false),
                    TableName = table.Column<string>(type: "TEXT", nullable: false),
                    Operation = table.Column<string>(type: "TEXT", maxLength: 1, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_changes", x => new { x.ChangeSetId, x.Seq });
                    table.CheckConstraint("CK_messaging_changes_Operation", "\"Operation\" IN ('I', 'U', 'D')");
                    table.ForeignKey(
                        name: "FK_messaging_changes_messaging_change_sets_ChangeSetId",
                        column: x => x.ChangeSetId,
                        principalTable: "messaging_change_sets",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_topic_configs",
                columns: table => new
                {
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    SegmentBytes = table.Column<int>(type: "INTEGER", nullable: false),
                    SegmentMs = table.Column<long>(type: "INTEGER", nullable: false),
                    IndexIntervalBytes = table.Column<int>(type: "INTEGER", nullable: false),
                    RetentionMs = table.Column<long>(type: "INTEGER", nullable: false),
                    CleanupPolicyCode = table.Column<string>(type: "TEXT", nullable: false),
                    DeleteRetentionMs = table.Column<long>(type: "INTEGER", nullable: false),
                    MinCleanableDirtyRatio = table.Column<double>(type: "REAL", nullable: false),
                    FsyncPolicyCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_topic_configs", x => x.TopicId);
                    table.CheckConstraint("CK_messaging_topic_configs_DeleteRetentionMs", "\"DeleteRetentionMs\" >= 0");
                    table.CheckConstraint("CK_messaging_topic_configs_IndexIntervalBytes", "\"IndexIntervalBytes\" >= 0");
                    table.CheckConstraint("CK_messaging_topic_configs_MinCleanableDirtyRatio", "\"MinCleanableDirtyRatio\" >= 0 AND \"MinCleanableDirtyRatio\" <= 1");
                    table.CheckConstraint("CK_messaging_topic_configs_RetentionMs", "\"RetentionMs\" > 0");
                    table.CheckConstraint("CK_messaging_topic_configs_SegmentBytes", "\"SegmentBytes\" >= 1024");
                    table.CheckConstraint("CK_messaging_topic_configs_SegmentMs", "\"SegmentMs\" > 0");
                    table.ForeignKey(
                        name: "FK_messaging_topic_configs_messaging_cleanup_policies_CleanupPolicyCode",
                        column: x => x.CleanupPolicyCode,
                        principalTable: "messaging_cleanup_policies",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_topic_configs_messaging_fsync_policies_FsyncPolicyCode",
                        column: x => x.FsyncPolicyCode,
                        principalTable: "messaging_fsync_policies",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_topic_configs_messaging_topics_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topics",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_change_columns",
                columns: table => new
                {
                    ChangeSetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Seq = table.Column<int>(type: "INTEGER", nullable: false),
                    Column = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_change_columns", x => new { x.ChangeSetId, x.Seq, x.Column });
                    table.ForeignKey(
                        name: "FK_messaging_change_columns_messaging_changes_ChangeSetId_Seq",
                        columns: x => new { x.ChangeSetId, x.Seq },
                        principalTable: "messaging_changes",
                        principalColumns: new[] { "ChangeSetId", "Seq" },
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_change_keys",
                columns: table => new
                {
                    ChangeSetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Seq = table.Column<int>(type: "INTEGER", nullable: false),
                    KeyColumn = table.Column<string>(type: "TEXT", nullable: false),
                    KeyValue = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_change_keys", x => new { x.ChangeSetId, x.Seq, x.KeyColumn });
                    table.ForeignKey(
                        name: "FK_messaging_change_keys_messaging_changes_ChangeSetId_Seq",
                        columns: x => new { x.ChangeSetId, x.Seq },
                        principalTable: "messaging_changes",
                        principalColumns: new[] { "ChangeSetId", "Seq" },
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_topic_flush_intervals",
                columns: table => new
                {
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    IntervalMs = table.Column<long>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_topic_flush_intervals", x => x.TopicId);
                    table.CheckConstraint("CK_messaging_topic_flush_intervals_IntervalMs", "\"IntervalMs\" > 0");
                    table.ForeignKey(
                        name: "FK_messaging_topic_flush_intervals_messaging_topic_configs_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topic_configs",
                        principalColumn: "TopicId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_topic_flush_messages",
                columns: table => new
                {
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Messages = table.Column<long>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_topic_flush_messages", x => x.TopicId);
                    table.CheckConstraint("CK_messaging_topic_flush_messages_Messages", "\"Messages\" > 0");
                    table.ForeignKey(
                        name: "FK_messaging_topic_flush_messages_messaging_topic_configs_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topic_configs",
                        principalColumn: "TopicId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_topic_retention_bytes",
                columns: table => new
                {
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    RetentionBytes = table.Column<long>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_topic_retention_bytes", x => x.TopicId);
                    table.CheckConstraint("CK_messaging_topic_retention_bytes_RetentionBytes", "\"RetentionBytes\" > 0");
                    table.ForeignKey(
                        name: "FK_messaging_topic_retention_bytes_messaging_topic_configs_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topic_configs",
                        principalColumn: "TopicId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_change_new_values",
                columns: table => new
                {
                    ChangeSetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Seq = table.Column<int>(type: "INTEGER", nullable: false),
                    Column = table.Column<string>(type: "TEXT", nullable: false),
                    NewValue = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_change_new_values", x => new { x.ChangeSetId, x.Seq, x.Column });
                    table.ForeignKey(
                        name: "FK_messaging_change_new_values_messaging_change_columns_ChangeSetId_Seq_Column",
                        columns: x => new { x.ChangeSetId, x.Seq, x.Column },
                        principalTable: "messaging_change_columns",
                        principalColumns: new[] { "ChangeSetId", "Seq", "Column" },
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_change_old_values",
                columns: table => new
                {
                    ChangeSetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Seq = table.Column<int>(type: "INTEGER", nullable: false),
                    Column = table.Column<string>(type: "TEXT", nullable: false),
                    OldValue = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_change_old_values", x => new { x.ChangeSetId, x.Seq, x.Column });
                    table.ForeignKey(
                        name: "FK_messaging_change_old_values_messaging_change_columns_ChangeSetId_Seq_Column",
                        columns: x => new { x.ChangeSetId, x.Seq, x.Column },
                        principalTable: "messaging_change_columns",
                        principalColumns: new[] { "ChangeSetId", "Seq", "Column" },
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.InsertData(
                table: "messaging_cleanup_policies",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "COMPACT", "Compact: keep the latest record per key" },
                    { "DELETE", "Delete segments past retention" },
                    { "DELETE_COMPACT", "Compact, and delete segments past retention" }
                });

            migrationBuilder.InsertData(
                table: "messaging_fsync_policies",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "ACK", "Fsync before acknowledgement" },
                    { "OS", "Left to the operating system" },
                    { "PERIODIC", "Fsync every N messages or N milliseconds, whichever comes first" }
                });

            migrationBuilder.CreateIndex(
                name: "IX_messaging_topic_configs_CleanupPolicyCode",
                table: "messaging_topic_configs",
                column: "CleanupPolicyCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_topic_configs_FsyncPolicyCode",
                table: "messaging_topic_configs",
                column: "FsyncPolicyCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_topics_Name",
                table: "messaging_topics",
                column: "Name",
                unique: true);
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropTable(
                name: "messaging_change_keys");

            migrationBuilder.DropTable(
                name: "messaging_change_new_values");

            migrationBuilder.DropTable(
                name: "messaging_change_old_values");

            migrationBuilder.DropTable(
                name: "messaging_topic_flush_intervals");

            migrationBuilder.DropTable(
                name: "messaging_topic_flush_messages");

            migrationBuilder.DropTable(
                name: "messaging_topic_retention_bytes");

            migrationBuilder.DropTable(
                name: "messaging_change_columns");

            migrationBuilder.DropTable(
                name: "messaging_topic_configs");

            migrationBuilder.DropTable(
                name: "messaging_changes");

            migrationBuilder.DropTable(
                name: "messaging_cleanup_policies");

            migrationBuilder.DropTable(
                name: "messaging_fsync_policies");

            migrationBuilder.DropTable(
                name: "messaging_topics");

            migrationBuilder.DropTable(
                name: "messaging_change_sets");
        }
    }
}
