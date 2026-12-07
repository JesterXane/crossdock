using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

#pragma warning disable CA1814 // Prefer jagged arrays over multidimensional

namespace Crossdock.Messaging.Data.Migrations
{
    /// <inheritdoc />
    public partial class MessagingReplayAndShadows : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.CreateTable(
                name: "messaging_group_action_codes",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_group_action_codes", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_position_codes",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_position_codes", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_result_sinks",
                columns: table => new
                {
                    GroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_result_sinks", x => x.GroupId);
                    table.ForeignKey(
                        name: "FK_messaging_result_sinks_messaging_consumer_groups_GroupId",
                        column: x => x.GroupId,
                        principalTable: "messaging_consumer_groups",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_result_sinks_messaging_topics_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topics",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_shadow_groups",
                columns: table => new
                {
                    ShadowGroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    LiveGroupId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_shadow_groups", x => x.ShadowGroupId);
                    table.CheckConstraint("CK_messaging_shadow_groups_NotItself", "\"ShadowGroupId\" <> \"LiveGroupId\"");
                    table.ForeignKey(
                        name: "FK_messaging_shadow_groups_messaging_consumer_groups_LiveGroupId",
                        column: x => x.LiveGroupId,
                        principalTable: "messaging_consumer_groups",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_shadow_groups_messaging_consumer_groups_ShadowGroupId",
                        column: x => x.ShadowGroupId,
                        principalTable: "messaging_consumer_groups",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_group_actions",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    GroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    ActionCode = table.Column<string>(type: "TEXT", nullable: false),
                    Actor = table.Column<string>(type: "TEXT", maxLength: 256, nullable: false),
                    At = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_group_actions", x => x.Id);
                    table.ForeignKey(
                        name: "FK_messaging_group_actions_messaging_group_action_codes_ActionCode",
                        column: x => x.ActionCode,
                        principalTable: "messaging_group_action_codes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_promotions",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    ShadowGroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    RetiredLiveGroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DrainTimeoutMs = table.Column<long>(type: "INTEGER", nullable: false),
                    LeasesRevoked = table.Column<int>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_promotions", x => x.ActionId);
                    table.CheckConstraint("CK_messaging_promotions_DrainTimeoutMs", "\"DrainTimeoutMs\" >= 0");
                    table.CheckConstraint("CK_messaging_promotions_LeasesRevoked", "\"LeasesRevoked\" >= 0");
                    table.ForeignKey(
                        name: "FK_messaging_promotions_messaging_group_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_group_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_rewinds",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    TargetCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_rewinds", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_rewinds_messaging_group_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_group_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_rewinds_messaging_position_codes_TargetCode",
                        column: x => x.TargetCode,
                        principalTable: "messaging_position_codes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_shadow_comparisons",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    ShadowGroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    LiveGroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Matches = table.Column<int>(type: "INTEGER", nullable: false),
                    Mismatches = table.Column<int>(type: "INTEGER", nullable: false),
                    Missing = table.Column<int>(type: "INTEGER", nullable: false),
                    Extra = table.Column<int>(type: "INTEGER", nullable: false),
                    Duplicates = table.Column<int>(type: "INTEGER", nullable: false),
                    LatencyMinMs = table.Column<long>(type: "INTEGER", nullable: false),
                    LatencyMedianMs = table.Column<long>(type: "INTEGER", nullable: false),
                    LatencyP95Ms = table.Column<long>(type: "INTEGER", nullable: false),
                    LatencyMaxMs = table.Column<long>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_shadow_comparisons", x => x.ActionId);
                    table.CheckConstraint("CK_messaging_shadow_comparisons_Counts", "\"Matches\" >= 0 AND \"Mismatches\" >= 0 AND \"Missing\" >= 0 AND \"Extra\" >= 0 AND \"Duplicates\" >= 0");
                    table.ForeignKey(
                        name: "FK_messaging_shadow_comparisons_messaging_group_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_group_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_shadow_creations",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    ShadowGroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    LiveGroupId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_shadow_creations", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_shadow_creations_messaging_group_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_group_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_shadow_removals",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    ShadowGroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    LiveGroupId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_shadow_removals", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_shadow_removals_messaging_group_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_group_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_start_positions",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    PositionCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_start_positions", x => x.ActionId);
                    table.CheckConstraint("CK_messaging_start_positions_PositionCode", "\"PositionCode\" <> 'OFFSETS'");
                    table.ForeignKey(
                        name: "FK_messaging_start_positions_messaging_group_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_group_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_start_positions_messaging_position_codes_PositionCode",
                        column: x => x.PositionCode,
                        principalTable: "messaging_position_codes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_dead_letter_supersedes",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DeadLetterActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    RewindActionId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_dead_letter_supersedes", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_supersedes_messaging_dead_letter_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_dead_letter_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_supersedes_messaging_dead_letter_records_DeadLetterActionId",
                        column: x => x.DeadLetterActionId,
                        principalTable: "messaging_dead_letter_records",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_dead_letter_supersedes_messaging_rewinds_RewindActionId",
                        column: x => x.RewindActionId,
                        principalTable: "messaging_rewinds",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_rewind_partitions",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    PartitionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    FromCommitted = table.Column<long>(type: "INTEGER", nullable: false),
                    ToOffset = table.Column<long>(type: "INTEGER", nullable: false),
                    StragglersSkipped = table.Column<int>(type: "INTEGER", nullable: false),
                    RetriesCleared = table.Column<int>(type: "INTEGER", nullable: false),
                    ParksCleared = table.Column<int>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_rewind_partitions", x => new { x.ActionId, x.PartitionId });
                    table.CheckConstraint("CK_messaging_rewind_partitions_Counts", "\"StragglersSkipped\" >= 0 AND \"RetriesCleared\" >= 0 AND \"ParksCleared\" >= 0");
                    table.CheckConstraint("CK_messaging_rewind_partitions_FromCommitted", "\"FromCommitted\" >= 0");
                    table.CheckConstraint("CK_messaging_rewind_partitions_ToOffset", "\"ToOffset\" >= 0");
                    table.ForeignKey(
                        name: "FK_messaging_rewind_partitions_messaging_rewinds_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_rewinds",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_rewind_times",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    AtUtc = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_rewind_times", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_rewind_times_messaging_rewinds_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_rewinds",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_rewind_waiting_partitions",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    PartitionId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_rewind_waiting_partitions", x => new { x.ActionId, x.PartitionId });
                    table.ForeignKey(
                        name: "FK_messaging_rewind_waiting_partitions_messaging_rewinds_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_rewinds",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_shadow_comparison_ignored_headers",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    HeaderName = table.Column<string>(type: "TEXT", maxLength: 256, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_shadow_comparison_ignored_headers", x => new { x.ActionId, x.HeaderName });
                    table.ForeignKey(
                        name: "FK_messaging_shadow_comparison_ignored_headers_messaging_shadow_comparisons_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_shadow_comparisons",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_start_position_partitions",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    PartitionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Offset = table.Column<long>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_start_position_partitions", x => new { x.ActionId, x.PartitionId });
                    table.CheckConstraint("CK_messaging_start_position_partitions_Offset", "\"Offset\" >= 0");
                    table.ForeignKey(
                        name: "FK_messaging_start_position_partitions_messaging_start_positions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_start_positions",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_start_position_times",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    AtUtc = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_start_position_times", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_start_position_times_messaging_start_positions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_start_positions",
                        principalColumn: "ActionId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.InsertData(
                table: "messaging_dead_letter_action_codes",
                columns: new[] { "Code", "Name" },
                values: new object[] { "SUPERSEDED", "A rewind delivers the letter's message again: resolved without processing" });

            migrationBuilder.InsertData(
                table: "messaging_group_action_codes",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "PROMOTED", "A shadow group took over its live group" },
                    { "REWOUND", "A group was rewound in a topic it reads" },
                    { "SHADOW_COMPARED", "A shadow's results were compared with the live group's" },
                    { "SHADOW_CREATED", "A shadow group was created for a live group" },
                    { "SHADOW_REMOVED", "A shadow group was removed without promotion" },
                    { "START_POSITION", "A group started reading a topic at a position" }
                });

            migrationBuilder.InsertData(
                table: "messaging_position_codes",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "EARLIEST", "Every partition's log start" },
                    { "LATEST", "Every partition's log end" },
                    { "OFFSETS", "Given offsets in given partitions" },
                    { "TIME", "The first offset stamped at or after a time" }
                });

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_supersedes_DeadLetterActionId",
                table: "messaging_dead_letter_supersedes",
                column: "DeadLetterActionId",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_dead_letter_supersedes_RewindActionId",
                table: "messaging_dead_letter_supersedes",
                column: "RewindActionId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_group_actions_ActionCode",
                table: "messaging_group_actions",
                column: "ActionCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_group_actions_GroupId",
                table: "messaging_group_actions",
                column: "GroupId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_promotions_RetiredLiveGroupId",
                table: "messaging_promotions",
                column: "RetiredLiveGroupId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_promotions_ShadowGroupId",
                table: "messaging_promotions",
                column: "ShadowGroupId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_result_sinks_TopicId",
                table: "messaging_result_sinks",
                column: "TopicId",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_rewind_partitions_PartitionId",
                table: "messaging_rewind_partitions",
                column: "PartitionId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_rewinds_TargetCode",
                table: "messaging_rewinds",
                column: "TargetCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_rewinds_TopicId",
                table: "messaging_rewinds",
                column: "TopicId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_shadow_comparisons_ShadowGroupId",
                table: "messaging_shadow_comparisons",
                column: "ShadowGroupId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_shadow_creations_ShadowGroupId",
                table: "messaging_shadow_creations",
                column: "ShadowGroupId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_shadow_groups_LiveGroupId",
                table: "messaging_shadow_groups",
                column: "LiveGroupId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_shadow_removals_ShadowGroupId",
                table: "messaging_shadow_removals",
                column: "ShadowGroupId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_start_position_partitions_PartitionId",
                table: "messaging_start_position_partitions",
                column: "PartitionId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_start_positions_PositionCode",
                table: "messaging_start_positions",
                column: "PositionCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_start_positions_TopicId",
                table: "messaging_start_positions",
                column: "TopicId");
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropTable(
                name: "messaging_dead_letter_supersedes");

            migrationBuilder.DropTable(
                name: "messaging_promotions");

            migrationBuilder.DropTable(
                name: "messaging_result_sinks");

            migrationBuilder.DropTable(
                name: "messaging_rewind_partitions");

            migrationBuilder.DropTable(
                name: "messaging_rewind_times");

            migrationBuilder.DropTable(
                name: "messaging_rewind_waiting_partitions");

            migrationBuilder.DropTable(
                name: "messaging_shadow_comparison_ignored_headers");

            migrationBuilder.DropTable(
                name: "messaging_shadow_creations");

            migrationBuilder.DropTable(
                name: "messaging_shadow_groups");

            migrationBuilder.DropTable(
                name: "messaging_shadow_removals");

            migrationBuilder.DropTable(
                name: "messaging_start_position_partitions");

            migrationBuilder.DropTable(
                name: "messaging_start_position_times");

            migrationBuilder.DropTable(
                name: "messaging_rewinds");

            migrationBuilder.DropTable(
                name: "messaging_shadow_comparisons");

            migrationBuilder.DropTable(
                name: "messaging_start_positions");

            migrationBuilder.DropTable(
                name: "messaging_group_actions");

            migrationBuilder.DropTable(
                name: "messaging_position_codes");

            migrationBuilder.DropTable(
                name: "messaging_group_action_codes");

            migrationBuilder.DeleteData(
                table: "messaging_dead_letter_action_codes",
                keyColumn: "Code",
                keyValue: "SUPERSEDED");
        }
    }
}
