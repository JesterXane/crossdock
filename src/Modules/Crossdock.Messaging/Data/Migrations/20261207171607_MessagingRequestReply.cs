using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

#pragma warning disable CA1814 // Prefer jagged arrays over multidimensional

namespace Crossdock.Messaging.Data.Migrations
{
    /// <inheritdoc />
    public partial class MessagingRequestReply : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.CreateTable(
                name: "messaging_cancelled_request_skips",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    CorrelationId = table.Column<Guid>(type: "TEXT", nullable: false),
                    GroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    PartitionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Offset = table.Column<long>(type: "INTEGER", nullable: false),
                    Actor = table.Column<string>(type: "TEXT", maxLength: 256, nullable: false),
                    At = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_cancelled_request_skips", x => x.Id);
                    table.CheckConstraint("CK_messaging_cancelled_request_skips_Offset", "\"Offset\" >= 0");
                });

            migrationBuilder.CreateTable(
                name: "messaging_late_reply_reasons",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_late_reply_reasons", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_reply_inboxes",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    InstanceId = table.Column<string>(type: "TEXT", maxLength: 249, nullable: false),
                    CreatedAt = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_reply_inboxes", x => x.Id);
                    table.ForeignKey(
                        name: "FK_messaging_reply_inboxes_messaging_topics_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topics",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_request_end_codes",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_request_end_codes", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_request_target_kinds",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_request_target_kinds", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_late_replies",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    CorrelationId = table.Column<Guid>(type: "TEXT", nullable: false),
                    ReasonCode = table.Column<string>(type: "TEXT", nullable: false),
                    Actor = table.Column<string>(type: "TEXT", maxLength: 256, nullable: false),
                    At = table.Column<DateTime>(type: "TEXT", nullable: false),
                    InboxId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_late_replies", x => x.Id);
                    table.ForeignKey(
                        name: "FK_messaging_late_replies_messaging_late_reply_reasons_ReasonCode",
                        column: x => x.ReasonCode,
                        principalTable: "messaging_late_reply_reasons",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_request_ends",
                columns: table => new
                {
                    CorrelationId = table.Column<Guid>(type: "TEXT", nullable: false),
                    EndCode = table.Column<string>(type: "TEXT", nullable: false),
                    Actor = table.Column<string>(type: "TEXT", maxLength: 256, nullable: false),
                    At = table.Column<DateTime>(type: "TEXT", nullable: false),
                    InboxId = table.Column<Guid>(type: "TEXT", nullable: false),
                    TargetKindCode = table.Column<string>(type: "TEXT", nullable: false),
                    TargetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    TimeoutMs = table.Column<long>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_request_ends", x => x.CorrelationId);
                    table.CheckConstraint("CK_messaging_request_ends_TimeoutMs", "\"TimeoutMs\" > 0");
                    table.ForeignKey(
                        name: "FK_messaging_request_ends_messaging_request_end_codes_EndCode",
                        column: x => x.EndCode,
                        principalTable: "messaging_request_end_codes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_request_ends_messaging_request_target_kinds_TargetKindCode",
                        column: x => x.TargetKindCode,
                        principalTable: "messaging_request_target_kinds",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_late_reply_positions",
                columns: table => new
                {
                    LateReplyId = table.Column<Guid>(type: "TEXT", nullable: false),
                    InboxPartitionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    InboxOffset = table.Column<long>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_late_reply_positions", x => x.LateReplyId);
                    table.CheckConstraint("CK_messaging_late_reply_positions_InboxOffset", "\"InboxOffset\" >= 0");
                    table.ForeignKey(
                        name: "FK_messaging_late_reply_positions_messaging_late_replies_LateReplyId",
                        column: x => x.LateReplyId,
                        principalTable: "messaging_late_replies",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_late_reply_responders",
                columns: table => new
                {
                    LateReplyId = table.Column<Guid>(type: "TEXT", nullable: false),
                    RepliedBy = table.Column<string>(type: "TEXT", maxLength: 256, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_late_reply_responders", x => x.LateReplyId);
                    table.ForeignKey(
                        name: "FK_messaging_late_reply_responders_messaging_late_replies_LateReplyId",
                        column: x => x.LateReplyId,
                        principalTable: "messaging_late_replies",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_unstored_late_replies",
                columns: table => new
                {
                    LateReplyId = table.Column<Guid>(type: "TEXT", nullable: false),
                    CorrelationId = table.Column<Guid>(type: "TEXT", nullable: false),
                    ReasonCode = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false),
                    RepliedBy = table.Column<string>(type: "TEXT", maxLength: 256, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_unstored_late_replies", x => x.LateReplyId);
                    table.ForeignKey(
                        name: "FK_messaging_unstored_late_replies_messaging_late_replies_LateReplyId",
                        column: x => x.LateReplyId,
                        principalTable: "messaging_late_replies",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.InsertData(
                table: "messaging_late_reply_reasons",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "CANCELLED", "The reply came after its caller had cancelled the request" },
                    { "DUPLICATE", "A second reply to a request that already had one (a retried request answered twice)" },
                    { "INBOX_EXPIRED", "The reply's inbox expired before the reply was read" },
                    { "TIMED_OUT", "The reply came after its caller had timed out" },
                    { "UNMATCHED", "No caller waited for the reply, and none had ended within the keep window" }
                });

            migrationBuilder.InsertData(
                table: "messaging_request_end_codes",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "CANCELLED", "The request was cancelled before a reply arrived" },
                    { "TIMED_OUT", "No reply arrived before the request's timeout" }
                });

            migrationBuilder.InsertData(
                table: "messaging_request_target_kinds",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "EXCHANGE", "An exchange, routed by its bindings" },
                    { "QUEUE", "A queue (through the default exchange)" },
                    { "TOPIC", "A topic" }
                });

            migrationBuilder.CreateIndex(
                name: "IX_messaging_cancelled_request_skips_CorrelationId",
                table: "messaging_cancelled_request_skips",
                column: "CorrelationId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_cancelled_request_skips_GroupId_PartitionId_Offset",
                table: "messaging_cancelled_request_skips",
                columns: new[] { "GroupId", "PartitionId", "Offset" },
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_late_replies_CorrelationId",
                table: "messaging_late_replies",
                column: "CorrelationId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_late_replies_InboxId",
                table: "messaging_late_replies",
                column: "InboxId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_late_replies_ReasonCode",
                table: "messaging_late_replies",
                column: "ReasonCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_late_reply_positions_InboxPartitionId_InboxOffset",
                table: "messaging_late_reply_positions",
                columns: new[] { "InboxPartitionId", "InboxOffset" },
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_reply_inboxes_InstanceId",
                table: "messaging_reply_inboxes",
                column: "InstanceId",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_reply_inboxes_TopicId",
                table: "messaging_reply_inboxes",
                column: "TopicId",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_request_ends_EndCode",
                table: "messaging_request_ends",
                column: "EndCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_request_ends_InboxId",
                table: "messaging_request_ends",
                column: "InboxId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_request_ends_TargetKindCode_TargetId",
                table: "messaging_request_ends",
                columns: new[] { "TargetKindCode", "TargetId" });

            migrationBuilder.CreateIndex(
                name: "IX_messaging_unstored_late_replies_CorrelationId_ReasonCode_RepliedBy",
                table: "messaging_unstored_late_replies",
                columns: new[] { "CorrelationId", "ReasonCode", "RepliedBy" },
                unique: true);
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropTable(
                name: "messaging_cancelled_request_skips");

            migrationBuilder.DropTable(
                name: "messaging_late_reply_positions");

            migrationBuilder.DropTable(
                name: "messaging_late_reply_responders");

            migrationBuilder.DropTable(
                name: "messaging_reply_inboxes");

            migrationBuilder.DropTable(
                name: "messaging_request_ends");

            migrationBuilder.DropTable(
                name: "messaging_unstored_late_replies");

            migrationBuilder.DropTable(
                name: "messaging_request_end_codes");

            migrationBuilder.DropTable(
                name: "messaging_request_target_kinds");

            migrationBuilder.DropTable(
                name: "messaging_late_replies");

            migrationBuilder.DropTable(
                name: "messaging_late_reply_reasons");
        }
    }
}
