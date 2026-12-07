using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

#pragma warning disable CA1814 // Prefer jagged arrays over multidimensional

namespace Crossdock.Messaging.Data.Migrations
{
    /// <inheritdoc />
    public partial class MessagingRetriesAndDeadLetters : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.CreateTable(
                name: "messaging_dead_letter_action_codes",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_dead_letter_action_codes", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_dead_letter_queues",
                columns: table => new
                {
                    GroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    SourceTopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DlqTopicId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_dead_letter_queues", x => new { x.GroupId, x.SourceTopicId });
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_queues_messaging_consumer_groups_GroupId",
                        column: x => x.GroupId,
                        principalTable: "messaging_consumer_groups",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_queues_messaging_topics_DlqTopicId",
                        column: x => x.DlqTopicId,
                        principalTable: "messaging_topics",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_dead_letter_reason_codes",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_dead_letter_reason_codes", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_subscription_retry_policies",
                columns: table => new
                {
                    GroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    MaxAttempts = table.Column<int>(type: "INTEGER", nullable: false),
                    InitialBackoffMs = table.Column<long>(type: "INTEGER", nullable: false),
                    BackoffMultiplier = table.Column<double>(type: "REAL", nullable: false),
                    MaxBackoffMs = table.Column<long>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_subscription_retry_policies", x => new { x.GroupId, x.TopicId });
                    table.CheckConstraint("CK_messaging_subscription_retry_policies_BackoffMultiplier", "\"BackoffMultiplier\" >= 1 AND \"BackoffMultiplier\" <= 10.0");
                    table.CheckConstraint("CK_messaging_subscription_retry_policies_InitialBackoffMs", "\"InitialBackoffMs\" >= 0");
                    table.CheckConstraint("CK_messaging_subscription_retry_policies_MaxAttempts", "\"MaxAttempts\" >= 1 AND \"MaxAttempts\" <= 1000");
                    table.CheckConstraint("CK_messaging_subscription_retry_policies_MaxBackoffMs", "\"MaxBackoffMs\" >= \"InitialBackoffMs\" AND \"MaxBackoffMs\" <= 86400000");
                    table.ForeignKey(
                        name: "FK_messaging_subscription_retry_policies_messaging_group_subscriptions_GroupId_TopicId",
                        columns: x => new { x.GroupId, x.TopicId },
                        principalTable: "messaging_group_subscriptions",
                        principalColumns: new[] { "GroupId", "TopicId" },
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_dead_letter_actions",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    GroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    ActionCode = table.Column<string>(type: "TEXT", nullable: false),
                    Actor = table.Column<string>(type: "TEXT", maxLength: 256, nullable: false),
                    At = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_dead_letter_actions", x => x.Id);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_actions_messaging_consumer_groups_GroupId",
                        column: x => x.GroupId,
                        principalTable: "messaging_consumer_groups",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_actions_messaging_dead_letter_action_codes_ActionCode",
                        column: x => x.ActionCode,
                        principalTable: "messaging_dead_letter_action_codes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_dead_letter_records",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DeadLetterId = table.Column<Guid>(type: "TEXT", nullable: false),
                    SourcePartitionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    SourceOffset = table.Column<long>(type: "INTEGER", nullable: false),
                    DlqPartitionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DlqOffset = table.Column<long>(type: "INTEGER", nullable: false),
                    ReasonCode = table.Column<string>(type: "TEXT", nullable: false),
                    Attempts = table.Column<int>(type: "INTEGER", nullable: false),
                    DeadLetteredAt = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_dead_letter_records", x => x.ActionId);
                    table.CheckConstraint("CK_messaging_dead_letter_records_Attempts", "\"Attempts\" >= 1");
                    table.CheckConstraint("CK_messaging_dead_letter_records_DlqOffset", "\"DlqOffset\" >= 0");
                    table.CheckConstraint("CK_messaging_dead_letter_records_SourceOffset", "\"SourceOffset\" >= 0");
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_records_messaging_dead_letter_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_records_messaging_dead_letter_reason_codes_ReasonCode",
                        column: x => x.ReasonCode,
                        principalTable: "messaging_dead_letter_reason_codes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_redrive_filter_keys",
                columns: table => new
                {
                    RedriveActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Key = table.Column<byte[]>(type: "BLOB", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_redrive_filter_keys", x => new { x.RedriveActionId, x.Key });
                    table.ForeignKey(
                        name: "FK_messaging_redrive_filter_keys_messaging_dead_letter_actions_RedriveActionId",
                        column: x => x.RedriveActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_redrive_filter_partitions",
                columns: table => new
                {
                    RedriveActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    SourcePartitionId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_redrive_filter_partitions", x => new { x.RedriveActionId, x.SourcePartitionId });
                    table.ForeignKey(
                        name: "FK_messaging_redrive_filter_partitions_messaging_dead_letter_actions_RedriveActionId",
                        column: x => x.RedriveActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_redrive_filter_reasons",
                columns: table => new
                {
                    RedriveActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Text = table.Column<string>(type: "TEXT", maxLength: 1024, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_redrive_filter_reasons", x => x.RedriveActionId);
                    table.ForeignKey(
                        name: "FK_messaging_redrive_filter_reasons_messaging_dead_letter_actions_RedriveActionId",
                        column: x => x.RedriveActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_redrive_filter_time_ranges",
                columns: table => new
                {
                    RedriveActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    FromUtc = table.Column<DateTime>(type: "TEXT", nullable: false),
                    ToUtc = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_redrive_filter_time_ranges", x => x.RedriveActionId);
                    table.CheckConstraint("CK_messaging_redrive_filter_time_ranges_Range", "\"FromUtc\" < \"ToUtc\"");
                    table.ForeignKey(
                        name: "FK_messaging_redrive_filter_time_ranges_messaging_dead_letter_actions_RedriveActionId",
                        column: x => x.RedriveActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_dead_letter_discards",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DeadLetterActionId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_dead_letter_discards", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_discards_messaging_dead_letter_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_discards_messaging_dead_letter_records_DeadLetterActionId",
                        column: x => x.DeadLetterActionId,
                        principalTable: "messaging_dead_letter_records",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_dead_letter_keys",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Key = table.Column<byte[]>(type: "BLOB", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_dead_letter_keys", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_keys_messaging_dead_letter_records_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_dead_letter_records",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_dead_letter_reason_details",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Detail = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_dead_letter_reason_details", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_reason_details_messaging_dead_letter_records_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_dead_letter_records",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_dead_letter_redrive_origins",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    RedriveActionId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_dead_letter_redrive_origins", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_redrive_origins_messaging_dead_letter_actions_RedriveActionId",
                        column: x => x.RedriveActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_redrive_origins_messaging_dead_letter_records_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_dead_letter_records",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_dead_letter_releases",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DeadLetterActionId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_dead_letter_releases", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_releases_messaging_dead_letter_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_releases_messaging_dead_letter_records_DeadLetterActionId",
                        column: x => x.DeadLetterActionId,
                        principalTable: "messaging_dead_letter_records",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_redrive_completions",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    RedriveActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DeadLetterActionId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_redrive_completions", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_redrive_completions_messaging_dead_letter_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_redrive_completions_messaging_dead_letter_actions_RedriveActionId",
                        column: x => x.RedriveActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_redrive_completions_messaging_dead_letter_records_DeadLetterActionId",
                        column: x => x.DeadLetterActionId,
                        principalTable: "messaging_dead_letter_records",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_redrive_filter_dead_letters",
                columns: table => new
                {
                    RedriveActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DeadLetterActionId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_redrive_filter_dead_letters", x => new { x.RedriveActionId, x.DeadLetterActionId });
                    table.ForeignKey(
                        name: "FK_messaging_redrive_filter_dead_letters_messaging_dead_letter_actions_RedriveActionId",
                        column: x => x.RedriveActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_redrive_filter_dead_letters_messaging_dead_letter_records_DeadLetterActionId",
                        column: x => x.DeadLetterActionId,
                        principalTable: "messaging_dead_letter_records",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_redrive_items",
                columns: table => new
                {
                    RedriveActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DeadLetterActionId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_redrive_items", x => new { x.RedriveActionId, x.DeadLetterActionId });
                    table.ForeignKey(
                        name: "FK_messaging_redrive_items_messaging_dead_letter_actions_RedriveActionId",
                        column: x => x.RedriveActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_redrive_items_messaging_dead_letter_records_DeadLetterActionId",
                        column: x => x.DeadLetterActionId,
                        principalTable: "messaging_dead_letter_records",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.InsertData(
                table: "messaging_dead_letter_action_codes",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "DEAD_LETTERED", "Given up on after its attempts and stored in the dead-letter queue" },
                    { "DISCARDED", "A dead letter discarded" },
                    { "REDRIVE_COMPLETED", "A redriven dead letter was processed and acked" },
                    { "REDRIVEN", "Dead letters sent back to their subscription" },
                    { "RELEASED", "A parked key released: its dead letter is skipped" }
                });

            migrationBuilder.InsertData(
                table: "messaging_dead_letter_reason_codes",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "NACK", "The member nacked it" },
                    { "VISIBILITY_TIMEOUT", "Its lease expired before it was acked" }
                });

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_actions_ActionCode",
                table: "messaging_dead_letter_actions",
                column: "ActionCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_actions_GroupId_TopicId",
                table: "messaging_dead_letter_actions",
                columns: new[] { "GroupId", "TopicId" });

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_actions_TopicId",
                table: "messaging_dead_letter_actions",
                column: "TopicId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_discards_DeadLetterActionId",
                table: "messaging_dead_letter_discards",
                column: "DeadLetterActionId",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_queues_DlqTopicId",
                table: "messaging_dead_letter_queues",
                column: "DlqTopicId",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_records_DeadLetterId",
                table: "messaging_dead_letter_records",
                column: "DeadLetterId",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_records_DlqPartitionId_DlqOffset",
                table: "messaging_dead_letter_records",
                columns: new[] { "DlqPartitionId", "DlqOffset" },
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_records_ReasonCode",
                table: "messaging_dead_letter_records",
                column: "ReasonCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_redrive_origins_RedriveActionId",
                table: "messaging_dead_letter_redrive_origins",
                column: "RedriveActionId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_releases_DeadLetterActionId",
                table: "messaging_dead_letter_releases",
                column: "DeadLetterActionId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_redrive_completions_DeadLetterActionId",
                table: "messaging_redrive_completions",
                column: "DeadLetterActionId",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_redrive_completions_RedriveActionId",
                table: "messaging_redrive_completions",
                column: "RedriveActionId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_redrive_filter_dead_letters_DeadLetterActionId",
                table: "messaging_redrive_filter_dead_letters",
                column: "DeadLetterActionId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_redrive_items_DeadLetterActionId",
                table: "messaging_redrive_items",
                column: "DeadLetterActionId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_subscription_retry_policies_TopicId",
                table: "messaging_subscription_retry_policies",
                column: "TopicId");
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropTable(
                name: "messaging_dead_letter_discards");

            migrationBuilder.DropTable(
                name: "messaging_dead_letter_keys");

            migrationBuilder.DropTable(
                name: "messaging_dead_letter_queues");

            migrationBuilder.DropTable(
                name: "messaging_dead_letter_reason_details");

            migrationBuilder.DropTable(
                name: "messaging_dead_letter_redrive_origins");

            migrationBuilder.DropTable(
                name: "messaging_dead_letter_releases");

            migrationBuilder.DropTable(
                name: "messaging_redrive_completions");

            migrationBuilder.DropTable(
                name: "messaging_redrive_filter_dead_letters");

            migrationBuilder.DropTable(
                name: "messaging_redrive_filter_keys");

            migrationBuilder.DropTable(
                name: "messaging_redrive_filter_partitions");

            migrationBuilder.DropTable(
                name: "messaging_redrive_filter_reasons");

            migrationBuilder.DropTable(
                name: "messaging_redrive_filter_time_ranges");

            migrationBuilder.DropTable(
                name: "messaging_redrive_items");

            migrationBuilder.DropTable(
                name: "messaging_subscription_retry_policies");

            migrationBuilder.DropTable(
                name: "messaging_dead_letter_records");

            migrationBuilder.DropTable(
                name: "messaging_dead_letter_actions");

            migrationBuilder.DropTable(
                name: "messaging_dead_letter_reason_codes");

            migrationBuilder.DropTable(
                name: "messaging_dead_letter_action_codes");
        }
    }
}
