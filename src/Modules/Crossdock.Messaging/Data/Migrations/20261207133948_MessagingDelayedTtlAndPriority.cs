using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

#pragma warning disable CA1814 // Prefer jagged arrays over multidimensional

namespace Crossdock.Messaging.Data.Migrations
{
    /// <inheritdoc />
    public partial class MessagingDelayedTtlAndPriority : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.CreateTable(
                name: "messaging_queue_lanes",
                columns: table => new
                {
                    QueueId = table.Column<Guid>(type: "TEXT", nullable: false),
                    HighWeight = table.Column<int>(type: "INTEGER", nullable: false),
                    NormalWeight = table.Column<int>(type: "INTEGER", nullable: false),
                    LowWeight = table.Column<int>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_queue_lanes", x => x.QueueId);
                    table.CheckConstraint("CK_messaging_queue_lanes_Weights", "\"HighWeight\" BETWEEN 1 AND 100 AND \"NormalWeight\" BETWEEN 1 AND 100 AND \"LowWeight\" BETWEEN 1 AND 100");
                    table.ForeignKey(
                        name: "FK_messaging_queue_lanes_messaging_queues_QueueId",
                        column: x => x.QueueId,
                        principalTable: "messaging_queues",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_schedule_action_codes",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_schedule_action_codes", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_schedule_target_kinds",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_schedule_target_kinds", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_topic_ttls",
                columns: table => new
                {
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    TtlMs = table.Column<long>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_topic_ttls", x => x.TopicId);
                    table.CheckConstraint("CK_messaging_topic_ttls_TtlMs", "\"TtlMs\" > 0");
                    table.ForeignKey(
                        name: "FK_messaging_topic_ttls_messaging_topics_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topics",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_schedule_actions",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    ScheduleId = table.Column<Guid>(type: "TEXT", nullable: false),
                    ActionCode = table.Column<string>(type: "TEXT", nullable: false),
                    Actor = table.Column<string>(type: "TEXT", maxLength: 256, nullable: false),
                    At = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_schedule_actions", x => x.Id);
                    table.ForeignKey(
                        name: "FK_messaging_schedule_actions_messaging_schedule_action_codes_ActionCode",
                        column: x => x.ActionCode,
                        principalTable: "messaging_schedule_action_codes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_schedule_release_failures",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Reason = table.Column<string>(type: "TEXT", maxLength: 1024, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_schedule_release_failures", x => x.ActionId);
                    table.ForeignKey(
                        name: "FK_messaging_schedule_release_failures_messaging_schedule_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_schedule_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_scheduled_messages",
                columns: table => new
                {
                    ActionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    TargetKindCode = table.Column<string>(type: "TEXT", nullable: false),
                    TargetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DueAt = table.Column<DateTime>(type: "TEXT", nullable: false),
                    DelayPartitionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DelayOffset = table.Column<long>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_scheduled_messages", x => x.ActionId);
                    table.CheckConstraint("CK_messaging_scheduled_messages_DelayOffset", "\"DelayOffset\" >= 0");
                    table.ForeignKey(
                        name: "FK_messaging_scheduled_messages_messaging_schedule_actions_ActionId",
                        column: x => x.ActionId,
                        principalTable: "messaging_schedule_actions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_scheduled_messages_messaging_schedule_target_kinds_TargetKindCode",
                        column: x => x.TargetKindCode,
                        principalTable: "messaging_schedule_target_kinds",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.InsertData(
                table: "messaging_dead_letter_reason_codes",
                columns: new[] { "Code", "Name" },
                values: new object[] { "EXPIRED", "Its time to live ran out before it was delivered" });

            migrationBuilder.InsertData(
                table: "messaging_schedule_action_codes",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "CANCELLED", "A scheduled message was cancelled before it was due" },
                    { "RELEASED", "A scheduled message was due and was published to its target" },
                    { "SCHEDULED", "A message was scheduled for later delivery" }
                });

            migrationBuilder.InsertData(
                table: "messaging_schedule_target_kinds",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "EXCHANGE", "An exchange, routed with the bindings that exist when it is due" },
                    { "QUEUE", "A queue (through the default exchange)" },
                    { "TOPIC", "A topic" }
                });

            migrationBuilder.CreateIndex(
                name: "IX_messaging_schedule_actions_ActionCode",
                table: "messaging_schedule_actions",
                column: "ActionCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_schedule_actions_ScheduleId_ActionCode",
                table: "messaging_schedule_actions",
                columns: new[] { "ScheduleId", "ActionCode" },
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_scheduled_messages_DelayPartitionId_DelayOffset",
                table: "messaging_scheduled_messages",
                columns: new[] { "DelayPartitionId", "DelayOffset" },
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_scheduled_messages_TargetKindCode_TargetId",
                table: "messaging_scheduled_messages",
                columns: new[] { "TargetKindCode", "TargetId" });
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropTable(
                name: "messaging_queue_lanes");

            migrationBuilder.DropTable(
                name: "messaging_schedule_release_failures");

            migrationBuilder.DropTable(
                name: "messaging_scheduled_messages");

            migrationBuilder.DropTable(
                name: "messaging_topic_ttls");

            migrationBuilder.DropTable(
                name: "messaging_schedule_actions");

            migrationBuilder.DropTable(
                name: "messaging_schedule_target_kinds");

            migrationBuilder.DropTable(
                name: "messaging_schedule_action_codes");

            migrationBuilder.DeleteData(
                table: "messaging_dead_letter_reason_codes",
                keyColumn: "Code",
                keyValue: "EXPIRED");
        }
    }
}
