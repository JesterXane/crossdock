using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Crossdock.Messaging.Data.Migrations
{
    /// <inheritdoc />
    public partial class MessagingConsumerGroups : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            // Topics with auto-scaling on get the approved default lag limit: 100 messages per second.
            migrationBuilder.AddColumn<long>(
                name: "SplitLagGrowthPerSecond",
                table: "messaging_topic_autoscale",
                type: "INTEGER",
                nullable: false,
                defaultValue: 100L);

            migrationBuilder.CreateTable(
                name: "messaging_consumer_groups",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", maxLength: 249, nullable: false),
                    CreatedAt = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_consumer_groups", x => x.Id);
                });

            migrationBuilder.CreateTable(
                name: "messaging_group_settings",
                columns: table => new
                {
                    GroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    SessionTimeoutMs = table.Column<long>(type: "INTEGER", nullable: false),
                    VisibilityTimeoutMs = table.Column<long>(type: "INTEGER", nullable: false),
                    MaxKeysInFlight = table.Column<int>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_group_settings", x => x.GroupId);
                    table.CheckConstraint("CK_messaging_group_settings_MaxKeysInFlight", "\"MaxKeysInFlight\" >= 1");
                    table.CheckConstraint("CK_messaging_group_settings_SessionTimeoutMs", "\"SessionTimeoutMs\" > 0");
                    table.CheckConstraint("CK_messaging_group_settings_VisibilityTimeoutMs", "\"VisibilityTimeoutMs\" > 0");
                    table.ForeignKey(
                        name: "FK_messaging_group_settings_messaging_consumer_groups_GroupId",
                        column: x => x.GroupId,
                        principalTable: "messaging_consumer_groups",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_group_static_members",
                columns: table => new
                {
                    GroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    InstanceId = table.Column<string>(type: "TEXT", maxLength: 249, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_group_static_members", x => new { x.GroupId, x.InstanceId });
                    table.ForeignKey(
                        name: "FK_messaging_group_static_members_messaging_consumer_groups_GroupId",
                        column: x => x.GroupId,
                        principalTable: "messaging_consumer_groups",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_group_subscriptions",
                columns: table => new
                {
                    GroupId = table.Column<Guid>(type: "TEXT", nullable: false),
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_group_subscriptions", x => new { x.GroupId, x.TopicId });
                    table.ForeignKey(
                        name: "FK_messaging_group_subscriptions_messaging_consumer_groups_GroupId",
                        column: x => x.GroupId,
                        principalTable: "messaging_consumer_groups",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_group_subscriptions_messaging_topics_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topics",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.AddCheckConstraint(
                name: "CK_messaging_topic_autoscale_SplitLagGrowthPerSecond",
                table: "messaging_topic_autoscale",
                sql: "\"SplitLagGrowthPerSecond\" > 0");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_consumer_groups_Name",
                table: "messaging_consumer_groups",
                column: "Name",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_group_subscriptions_TopicId",
                table: "messaging_group_subscriptions",
                column: "TopicId");
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropTable(
                name: "messaging_group_settings");

            migrationBuilder.DropTable(
                name: "messaging_group_static_members");

            migrationBuilder.DropTable(
                name: "messaging_group_subscriptions");

            migrationBuilder.DropTable(
                name: "messaging_consumer_groups");

            migrationBuilder.DropCheckConstraint(
                name: "CK_messaging_topic_autoscale_SplitLagGrowthPerSecond",
                table: "messaging_topic_autoscale");

            migrationBuilder.DropColumn(
                name: "SplitLagGrowthPerSecond",
                table: "messaging_topic_autoscale");
        }
    }
}
