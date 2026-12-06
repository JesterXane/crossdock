using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Crossdock.Messaging.Data.Migrations
{
    /// <inheritdoc />
    public partial class MessagingExchanges : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.CreateTable(
                name: "messaging_exchange_types",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_exchange_types", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_header_match_modes",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", maxLength: 32, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_header_match_modes", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "messaging_queues",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", maxLength: 241, nullable: false),
                    TopicId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_queues", x => x.Id);
                    table.ForeignKey(
                        name: "FK_messaging_queues_messaging_topics_TopicId",
                        column: x => x.TopicId,
                        principalTable: "messaging_topics",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_exchanges",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", maxLength: 238, nullable: false),
                    TypeCode = table.Column<string>(type: "TEXT", nullable: false),
                    CreatedAt = table.Column<DateTime>(type: "TEXT", nullable: false),
                    ExchangeTopicId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_exchanges", x => x.Id);
                    table.ForeignKey(
                        name: "FK_messaging_exchanges_messaging_exchange_types_TypeCode",
                        column: x => x.TypeCode,
                        principalTable: "messaging_exchange_types",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_exchanges_messaging_topics_ExchangeTopicId",
                        column: x => x.ExchangeTopicId,
                        principalTable: "messaging_topics",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_bindings",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    ExchangeId = table.Column<Guid>(type: "TEXT", nullable: false),
                    CreatedAt = table.Column<DateTime>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_bindings", x => x.Id);
                    table.ForeignKey(
                        name: "FK_messaging_bindings_messaging_exchanges_ExchangeId",
                        column: x => x.ExchangeId,
                        principalTable: "messaging_exchanges",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_exchange_alternates",
                columns: table => new
                {
                    ExchangeId = table.Column<Guid>(type: "TEXT", nullable: false),
                    AlternateExchangeId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_exchange_alternates", x => x.ExchangeId);
                    table.ForeignKey(
                        name: "FK_messaging_exchange_alternates_messaging_exchanges_AlternateExchangeId",
                        column: x => x.AlternateExchangeId,
                        principalTable: "messaging_exchanges",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_messaging_exchange_alternates_messaging_exchanges_ExchangeId",
                        column: x => x.ExchangeId,
                        principalTable: "messaging_exchanges",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_binding_exchange_targets",
                columns: table => new
                {
                    BindingId = table.Column<Guid>(type: "TEXT", nullable: false),
                    DestinationExchangeId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_binding_exchange_targets", x => x.BindingId);
                    table.ForeignKey(
                        name: "FK_messaging_binding_exchange_targets_messaging_bindings_BindingId",
                        column: x => x.BindingId,
                        principalTable: "messaging_bindings",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_binding_exchange_targets_messaging_exchanges_DestinationExchangeId",
                        column: x => x.DestinationExchangeId,
                        principalTable: "messaging_exchanges",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_binding_header_modes",
                columns: table => new
                {
                    BindingId = table.Column<Guid>(type: "TEXT", nullable: false),
                    ModeCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_binding_header_modes", x => x.BindingId);
                    table.ForeignKey(
                        name: "FK_messaging_binding_header_modes_messaging_bindings_BindingId",
                        column: x => x.BindingId,
                        principalTable: "messaging_bindings",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_binding_header_modes_messaging_header_match_modes_ModeCode",
                        column: x => x.ModeCode,
                        principalTable: "messaging_header_match_modes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_binding_queue_targets",
                columns: table => new
                {
                    BindingId = table.Column<Guid>(type: "TEXT", nullable: false),
                    QueueId = table.Column<Guid>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_binding_queue_targets", x => x.BindingId);
                    table.ForeignKey(
                        name: "FK_messaging_binding_queue_targets_messaging_bindings_BindingId",
                        column: x => x.BindingId,
                        principalTable: "messaging_bindings",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_messaging_binding_queue_targets_messaging_queues_QueueId",
                        column: x => x.QueueId,
                        principalTable: "messaging_queues",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "messaging_binding_routing_keys",
                columns: table => new
                {
                    BindingId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Pattern = table.Column<string>(type: "TEXT", maxLength: 255, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_binding_routing_keys", x => x.BindingId);
                    table.ForeignKey(
                        name: "FK_messaging_binding_routing_keys_messaging_bindings_BindingId",
                        column: x => x.BindingId,
                        principalTable: "messaging_bindings",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_binding_weights",
                columns: table => new
                {
                    BindingId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Weight = table.Column<int>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_binding_weights", x => x.BindingId);
                    table.CheckConstraint("CK_messaging_binding_weights_Weight", "\"Weight\" >= 1 AND \"Weight\" <= 1000");
                    table.ForeignKey(
                        name: "FK_messaging_binding_weights_messaging_bindings_BindingId",
                        column: x => x.BindingId,
                        principalTable: "messaging_bindings",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "messaging_binding_header_args",
                columns: table => new
                {
                    BindingId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false),
                    Value = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_messaging_binding_header_args", x => new { x.BindingId, x.Name });
                    table.ForeignKey(
                        name: "FK_messaging_binding_header_args_messaging_binding_header_modes_BindingId",
                        column: x => x.BindingId,
                        principalTable: "messaging_binding_header_modes",
                        principalColumn: "BindingId",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.InsertData(
                table: "messaging_exchange_types",
                column: "Code",
                values: new object[]
                {
                    "consistent-hash",
                    "direct",
                    "fanout",
                    "headers",
                    "topic"
                });

            migrationBuilder.InsertData(
                table: "messaging_header_match_modes",
                column: "Code",
                values: new object[]
                {
                    "all",
                    "all-with-x",
                    "any",
                    "any-with-x"
                });

            migrationBuilder.CreateIndex(
                name: "IX_messaging_binding_exchange_targets_DestinationExchangeId",
                table: "messaging_binding_exchange_targets",
                column: "DestinationExchangeId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_binding_header_modes_ModeCode",
                table: "messaging_binding_header_modes",
                column: "ModeCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_binding_queue_targets_QueueId",
                table: "messaging_binding_queue_targets",
                column: "QueueId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_bindings_ExchangeId",
                table: "messaging_bindings",
                column: "ExchangeId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_exchange_alternates_AlternateExchangeId",
                table: "messaging_exchange_alternates",
                column: "AlternateExchangeId");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_exchanges_ExchangeTopicId",
                table: "messaging_exchanges",
                column: "ExchangeTopicId",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_exchanges_Name",
                table: "messaging_exchanges",
                column: "Name",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_exchanges_TypeCode",
                table: "messaging_exchanges",
                column: "TypeCode");

            migrationBuilder.CreateIndex(
                name: "IX_messaging_queues_Name",
                table: "messaging_queues",
                column: "Name",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_messaging_queues_TopicId",
                table: "messaging_queues",
                column: "TopicId",
                unique: true);
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropTable(
                name: "messaging_binding_exchange_targets");

            migrationBuilder.DropTable(
                name: "messaging_binding_header_args");

            migrationBuilder.DropTable(
                name: "messaging_binding_queue_targets");

            migrationBuilder.DropTable(
                name: "messaging_binding_routing_keys");

            migrationBuilder.DropTable(
                name: "messaging_binding_weights");

            migrationBuilder.DropTable(
                name: "messaging_exchange_alternates");

            migrationBuilder.DropTable(
                name: "messaging_binding_header_modes");

            migrationBuilder.DropTable(
                name: "messaging_queues");

            migrationBuilder.DropTable(
                name: "messaging_bindings");

            migrationBuilder.DropTable(
                name: "messaging_header_match_modes");

            migrationBuilder.DropTable(
                name: "messaging_exchanges");

            migrationBuilder.DropTable(
                name: "messaging_exchange_types");
        }
    }
}
