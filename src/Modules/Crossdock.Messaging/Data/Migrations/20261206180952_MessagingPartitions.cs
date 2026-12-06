using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Crossdock.Messaging.Data.Migrations
{
    /// <inheritdoc />
    public partial class MessagingPartitions : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.CreateTable(
                name: "messaging_partitions",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    HashStart = table.Column<long>(type: "INTEGER", nullable: false),
                    HashEnd = table.Column<long>(type: "INTEGER", nullable: false),
                    CreatedAt = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_partitions", x => x.Id);
                    table.CheckConstraint("CK_messaging_partitions_HashRange", "\"HashStart\" <= \"HashEnd\"");
                    table.ForeignKey(
                        name: "FK_messaging_partitions_messaging_topics_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topics",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_topic_autoscale",
                columns: table => new
                {
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    WindowMs = table.Column<long>(type: "INTEGER", nullable: false),
                    SplitBytesPerSecond = table.Column<long>(type: "INTEGER", nullable: false),
                    SplitMessagesPerSecond = table.Column<long>(type: "INTEGER", nullable: false),
                    SplitSustainMs = table.Column<long>(type: "INTEGER", nullable: false),
                    MergeLoadRatio = table.Column<double>(type: "REAL", nullable: false),
                    MergeSustainMs = table.Column<long>(type: "INTEGER", nullable: false),
                    CooldownMs = table.Column<long>(type: "INTEGER", nullable: false),
                    HotKeyRatio = table.Column<double>(type: "REAL", nullable: false),
                    MinSideRatio = table.Column<double>(type: "REAL", nullable: false),
                    MultiWayLoadFactor = table.Column<double>(type: "REAL", nullable: false),
                    MaxSplitWays = table.Column<int>(type: "INTEGER", nullable: false),
                    KeySampleSize = table.Column<int>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_topic_autoscale", x => x.TopicId);
                    table.CheckConstraint("CK_messaging_topic_autoscale_CooldownMs", "\"CooldownMs\" >= 0");
                    table.CheckConstraint("CK_messaging_topic_autoscale_HotKeyRatio", "\"HotKeyRatio\" > 0 AND \"HotKeyRatio\" <= 1");
                    table.CheckConstraint("CK_messaging_topic_autoscale_KeySampleSize", "\"KeySampleSize\" >= 1");
                    table.CheckConstraint("CK_messaging_topic_autoscale_MaxSplitWays", "\"MaxSplitWays\" >= 2 AND \"MaxSplitWays\" <= 4");
                    table.CheckConstraint("CK_messaging_topic_autoscale_MergeLoadRatio", "\"MergeLoadRatio\" > 0 AND \"MergeLoadRatio\" < 1");
                    table.CheckConstraint("CK_messaging_topic_autoscale_MergeSustainMs", "\"MergeSustainMs\" >= 0");
                    table.CheckConstraint("CK_messaging_topic_autoscale_MinSideRatio", "\"MinSideRatio\" >= 0 AND \"MinSideRatio\" <= 0.5");
                    table.CheckConstraint("CK_messaging_topic_autoscale_MultiWayLoadFactor", "\"MultiWayLoadFactor\" >= 1");
                    table.CheckConstraint("CK_messaging_topic_autoscale_SplitBytesPerSecond", "\"SplitBytesPerSecond\" > 0");
                    table.CheckConstraint("CK_messaging_topic_autoscale_SplitMessagesPerSecond", "\"SplitMessagesPerSecond\" > 0");
                    table.CheckConstraint("CK_messaging_topic_autoscale_SplitSustainMs", "\"SplitSustainMs\" >= 0");
                    table.CheckConstraint("CK_messaging_topic_autoscale_WindowMs", "\"WindowMs\" >= 1000 AND \"WindowMs\" <= 900000");
                    table.ForeignKey(
                        name: "FK_messaging_topic_autoscale_messaging_topics_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topics",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_topic_partition_bounds",
                columns: table => new
                {
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false),
                    MinActive = table.Column<int>(type: "INTEGER", nullable: false),
                    MaxActive = table.Column<int>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_topic_partition_bounds", x => x.TopicId);
                    table.CheckConstraint("CK_messaging_topic_partition_bounds_MaxActive", "\"MaxActive\" >= \"MinActive\"");
                    table.CheckConstraint("CK_messaging_topic_partition_bounds_MinActive", "\"MinActive\" >= 1");
                    table.ForeignKey(
                        name: "FK_messaging_topic_partition_bounds_messaging_topics_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topics",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_partition_lineage",
                columns: table => new
                {
                    ChildId = table.Column<Guid>(type: "TEXT", nullable: false),
                    ParentId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_partition_lineage", x => new { x.ChildId, x.ParentId });
                    table.ForeignKey(
                        name: "FK_messaging_partition_lineage_messaging_partitions_ChildId",
                        column: x => x.ChildId,
                        principalTable: "messaging_partitions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_partition_lineage_messaging_partitions_ParentId",
                        column: x => x.ParentId,
                        principalTable: "messaging_partitions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_partition_seals",
                columns: table => new
                {
                    PartitionId = table.Column<Guid>(type: "TEXT", nullable: false),
                    SealedAt = table.Column<DateTime>(type: "TEXT", nullable: false),
                    EndOffset = table.Column<long>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_partition_seals", x => x.PartitionId);
                    table.CheckConstraint("CK_messaging_partition_seals_EndOffset", "\"EndOffset\" >= 0");
                    table.ForeignKey(
                        name: "FK_messaging_partition_seals_messaging_partitions_PartitionId",
                        column: x => x.PartitionId,
                        principalTable: "messaging_partitions",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateIndex(
                name: "IX_messaging_partition_lineage_ParentId",
                table: "messaging_partition_lineage",
                column: "ParentId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_partitions_TopicId",
                table: "messaging_partitions",
                column: "TopicId");
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropTable(
                name: "messaging_partition_lineage");

            migrationBuilder.DropTable(
                name: "messaging_partition_seals");

            migrationBuilder.DropTable(
                name: "messaging_topic_autoscale");

            migrationBuilder.DropTable(
                name: "messaging_topic_partition_bounds");

            migrationBuilder.DropTable(
                name: "messaging_partitions");
        }
    }
}
