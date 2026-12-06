using System;
using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

#pragma warning disable CA1814 // Prefer jagged arrays over multidimensional

namespace Crossdock.Pim.Data.Migrations
{
    /// <inheritdoc />
    public partial class PimFoundation : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.CreateTable(
                name: "pim_change_sets",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    Actor = table.Column<string>(type: "TEXT", nullable: false),
                    OccurredAtUtc = table.Column<DateTime>(type: "TEXT", nullable: false),
                    CorrelationId = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_change_sets", x => x.Id);
                });

            migrationBuilder.CreateTable(
                name: "pim_channels",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_channels", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "pim_code_schemes",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_code_schemes", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "pim_locales",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_locales", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "pim_measure_dimensions",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_measure_dimensions", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "pim_pack_level_roles",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_pack_level_roles", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "pim_package_types",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_package_types", x => x.Code);
                });

            migrationBuilder.CreateTable(
                name: "pim_changes",
                columns: table => new
                {
                    ChangeSetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Seq = table.Column<int>(type: "INTEGER", nullable: false),
                    TableName = table.Column<string>(type: "TEXT", nullable: false),
                    Operation = table.Column<string>(type: "TEXT", maxLength: 1, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_changes", x => new { x.ChangeSetId, x.Seq });
                    table.CheckConstraint("CK_pim_changes_Operation", "\"Operation\" IN ('I', 'U', 'D')");
                    table.ForeignKey(
                        name: "FK_pim_changes_pim_change_sets_ChangeSetId",
                        column: x => x.ChangeSetId,
                        principalTable: "pim_change_sets",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "pim_units_of_measure",
                columns: table => new
                {
                    Code = table.Column<string>(type: "TEXT", nullable: false),
                    Name = table.Column<string>(type: "TEXT", nullable: false),
                    DimensionCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_units_of_measure", x => x.Code);
                    table.ForeignKey(
                        name: "FK_pim_units_of_measure_pim_measure_dimensions_DimensionCode",
                        column: x => x.DimensionCode,
                        principalTable: "pim_measure_dimensions",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_contents_roles",
                columns: table => new
                {
                    LevelRoleCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_contents_roles", x => x.LevelRoleCode);
                    table.ForeignKey(
                        name: "FK_pim_contents_roles_pim_pack_level_roles_LevelRoleCode",
                        column: x => x.LevelRoleCode,
                        principalTable: "pim_pack_level_roles",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_external_level_role_codes",
                columns: table => new
                {
                    SchemeCode = table.Column<string>(type: "TEXT", nullable: false),
                    SchemeVersion = table.Column<string>(type: "TEXT", nullable: false),
                    ExternalCode = table.Column<string>(type: "TEXT", nullable: false),
                    InternalCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_external_level_role_codes", x => new { x.SchemeCode, x.SchemeVersion, x.ExternalCode });
                    table.ForeignKey(
                        name: "FK_pim_external_level_role_codes_pim_code_schemes_SchemeCode",
                        column: x => x.SchemeCode,
                        principalTable: "pim_code_schemes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_external_level_role_codes_pim_pack_level_roles_InternalCode",
                        column: x => x.InternalCode,
                        principalTable: "pim_pack_level_roles",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_pallet_config_roles",
                columns: table => new
                {
                    LevelRoleCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_pallet_config_roles", x => x.LevelRoleCode);
                    table.ForeignKey(
                        name: "FK_pim_pallet_config_roles_pim_pack_level_roles_LevelRoleCode",
                        column: x => x.LevelRoleCode,
                        principalTable: "pim_pack_level_roles",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_external_package_type_codes",
                columns: table => new
                {
                    SchemeCode = table.Column<string>(type: "TEXT", nullable: false),
                    SchemeVersion = table.Column<string>(type: "TEXT", nullable: false),
                    ExternalCode = table.Column<string>(type: "TEXT", nullable: false),
                    InternalCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_external_package_type_codes", x => new { x.SchemeCode, x.SchemeVersion, x.ExternalCode });
                    table.ForeignKey(
                        name: "FK_pim_external_package_type_codes_pim_code_schemes_SchemeCode",
                        column: x => x.SchemeCode,
                        principalTable: "pim_code_schemes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_external_package_type_codes_pim_package_types_InternalCode",
                        column: x => x.InternalCode,
                        principalTable: "pim_package_types",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_change_columns",
                columns: table => new
                {
                    ChangeSetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Seq = table.Column<int>(type: "INTEGER", nullable: false),
                    Column = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_change_columns", x => new { x.ChangeSetId, x.Seq, x.Column });
                    table.ForeignKey(
                        name: "FK_pim_change_columns_pim_changes_ChangeSetId_Seq",
                        columns: x => new { x.ChangeSetId, x.Seq },
                        principalTable: "pim_changes",
                        principalColumns: new[] { "ChangeSetId", "Seq" },
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "pim_change_keys",
                columns: table => new
                {
                    ChangeSetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Seq = table.Column<int>(type: "INTEGER", nullable: false),
                    KeyColumn = table.Column<string>(type: "TEXT", nullable: false),
                    KeyValue = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_change_keys", x => new { x.ChangeSetId, x.Seq, x.KeyColumn });
                    table.ForeignKey(
                        name: "FK_pim_change_keys_pim_changes_ChangeSetId_Seq",
                        columns: x => new { x.ChangeSetId, x.Seq },
                        principalTable: "pim_changes",
                        principalColumns: new[] { "ChangeSetId", "Seq" },
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "pim_external_unit_codes",
                columns: table => new
                {
                    SchemeCode = table.Column<string>(type: "TEXT", nullable: false),
                    SchemeVersion = table.Column<string>(type: "TEXT", nullable: false),
                    ExternalCode = table.Column<string>(type: "TEXT", nullable: false),
                    InternalCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_external_unit_codes", x => new { x.SchemeCode, x.SchemeVersion, x.ExternalCode });
                    table.ForeignKey(
                        name: "FK_pim_external_unit_codes_pim_code_schemes_SchemeCode",
                        column: x => x.SchemeCode,
                        principalTable: "pim_code_schemes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_external_unit_codes_pim_units_of_measure_InternalCode",
                        column: x => x.InternalCode,
                        principalTable: "pim_units_of_measure",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_items",
                columns: table => new
                {
                    Id = table.Column<Guid>(type: "TEXT", nullable: false),
                    Sku = table.Column<string>(type: "TEXT", nullable: false),
                    BaseUnitCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_items", x => x.Id);
                    table.ForeignKey(
                        name: "FK_pim_items_pim_units_of_measure_BaseUnitCode",
                        column: x => x.BaseUnitCode,
                        principalTable: "pim_units_of_measure",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_contents_rules",
                columns: table => new
                {
                    LevelRoleCode = table.Column<string>(type: "TEXT", nullable: false),
                    ContainedLevelRoleCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_contents_rules", x => new { x.LevelRoleCode, x.ContainedLevelRoleCode });
                    table.ForeignKey(
                        name: "FK_pim_contents_rules_pim_contents_roles_LevelRoleCode",
                        column: x => x.LevelRoleCode,
                        principalTable: "pim_contents_roles",
                        principalColumn: "LevelRoleCode",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_contents_rules_pim_pack_level_roles_ContainedLevelRoleCode",
                        column: x => x.ContainedLevelRoleCode,
                        principalTable: "pim_pack_level_roles",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_external_level_role_outbound",
                columns: table => new
                {
                    SchemeCode = table.Column<string>(type: "TEXT", nullable: false),
                    SchemeVersion = table.Column<string>(type: "TEXT", nullable: false),
                    InternalCode = table.Column<string>(type: "TEXT", nullable: false),
                    ExternalCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_external_level_role_outbound", x => new { x.SchemeCode, x.SchemeVersion, x.InternalCode });
                    table.ForeignKey(
                        name: "FK_pim_external_level_role_outbound_pim_code_schemes_SchemeCode",
                        column: x => x.SchemeCode,
                        principalTable: "pim_code_schemes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_external_level_role_outbound_pim_external_level_role_codes_SchemeCode_SchemeVersion_ExternalCode",
                        columns: x => new { x.SchemeCode, x.SchemeVersion, x.ExternalCode },
                        principalTable: "pim_external_level_role_codes",
                        principalColumns: new[] { "SchemeCode", "SchemeVersion", "ExternalCode" },
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_external_level_role_outbound_pim_pack_level_roles_InternalCode",
                        column: x => x.InternalCode,
                        principalTable: "pim_pack_level_roles",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_pallet_config_rules",
                columns: table => new
                {
                    LevelRoleCode = table.Column<string>(type: "TEXT", nullable: false),
                    ContainedLevelRoleCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_pallet_config_rules", x => new { x.LevelRoleCode, x.ContainedLevelRoleCode });
                    table.ForeignKey(
                        name: "FK_pim_pallet_config_rules_pim_pack_level_roles_ContainedLevelRoleCode",
                        column: x => x.ContainedLevelRoleCode,
                        principalTable: "pim_pack_level_roles",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_pallet_config_rules_pim_pallet_config_roles_LevelRoleCode",
                        column: x => x.LevelRoleCode,
                        principalTable: "pim_pallet_config_roles",
                        principalColumn: "LevelRoleCode",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_external_package_type_outbound",
                columns: table => new
                {
                    SchemeCode = table.Column<string>(type: "TEXT", nullable: false),
                    SchemeVersion = table.Column<string>(type: "TEXT", nullable: false),
                    InternalCode = table.Column<string>(type: "TEXT", nullable: false),
                    ExternalCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_external_package_type_outbound", x => new { x.SchemeCode, x.SchemeVersion, x.InternalCode });
                    table.ForeignKey(
                        name: "FK_pim_external_package_type_outbound_pim_code_schemes_SchemeCode",
                        column: x => x.SchemeCode,
                        principalTable: "pim_code_schemes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_external_package_type_outbound_pim_external_package_type_codes_SchemeCode_SchemeVersion_ExternalCode",
                        columns: x => new { x.SchemeCode, x.SchemeVersion, x.ExternalCode },
                        principalTable: "pim_external_package_type_codes",
                        principalColumns: new[] { "SchemeCode", "SchemeVersion", "ExternalCode" },
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_external_package_type_outbound_pim_package_types_InternalCode",
                        column: x => x.InternalCode,
                        principalTable: "pim_package_types",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_change_new_values",
                columns: table => new
                {
                    ChangeSetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Seq = table.Column<int>(type: "INTEGER", nullable: false),
                    Column = table.Column<string>(type: "TEXT", nullable: false),
                    NewValue = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_change_new_values", x => new { x.ChangeSetId, x.Seq, x.Column });
                    table.ForeignKey(
                        name: "FK_pim_change_new_values_pim_change_columns_ChangeSetId_Seq_Column",
                        columns: x => new { x.ChangeSetId, x.Seq, x.Column },
                        principalTable: "pim_change_columns",
                        principalColumns: new[] { "ChangeSetId", "Seq", "Column" },
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "pim_change_old_values",
                columns: table => new
                {
                    ChangeSetId = table.Column<Guid>(type: "TEXT", nullable: false),
                    Seq = table.Column<int>(type: "INTEGER", nullable: false),
                    Column = table.Column<string>(type: "TEXT", nullable: false),
                    OldValue = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_change_old_values", x => new { x.ChangeSetId, x.Seq, x.Column });
                    table.ForeignKey(
                        name: "FK_pim_change_old_values_pim_change_columns_ChangeSetId_Seq_Column",
                        columns: x => new { x.ChangeSetId, x.Seq, x.Column },
                        principalTable: "pim_change_columns",
                        principalColumns: new[] { "ChangeSetId", "Seq", "Column" },
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "pim_external_unit_outbound",
                columns: table => new
                {
                    SchemeCode = table.Column<string>(type: "TEXT", nullable: false),
                    SchemeVersion = table.Column<string>(type: "TEXT", nullable: false),
                    InternalCode = table.Column<string>(type: "TEXT", nullable: false),
                    ExternalCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_external_unit_outbound", x => new { x.SchemeCode, x.SchemeVersion, x.InternalCode });
                    table.ForeignKey(
                        name: "FK_pim_external_unit_outbound_pim_code_schemes_SchemeCode",
                        column: x => x.SchemeCode,
                        principalTable: "pim_code_schemes",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_external_unit_outbound_pim_external_unit_codes_SchemeCode_SchemeVersion_ExternalCode",
                        columns: x => new { x.SchemeCode, x.SchemeVersion, x.ExternalCode },
                        principalTable: "pim_external_unit_codes",
                        principalColumns: new[] { "SchemeCode", "SchemeVersion", "ExternalCode" },
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_external_unit_outbound_pim_units_of_measure_InternalCode",
                        column: x => x.InternalCode,
                        principalTable: "pim_units_of_measure",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_item_descriptions",
                columns: table => new
                {
                    ItemId = table.Column<Guid>(type: "TEXT", nullable: false),
                    LocaleCode = table.Column<string>(type: "TEXT", nullable: false),
                    ChannelCode = table.Column<string>(type: "TEXT", nullable: false),
                    Text = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_item_descriptions", x => new { x.ItemId, x.LocaleCode, x.ChannelCode });
                    table.ForeignKey(
                        name: "FK_pim_item_descriptions_pim_channels_ChannelCode",
                        column: x => x.ChannelCode,
                        principalTable: "pim_channels",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_item_descriptions_pim_items_ItemId",
                        column: x => x.ItemId,
                        principalTable: "pim_items",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_pim_item_descriptions_pim_locales_LocaleCode",
                        column: x => x.LocaleCode,
                        principalTable: "pim_locales",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_pack_levels",
                columns: table => new
                {
                    ItemId = table.Column<Guid>(type: "TEXT", nullable: false),
                    LevelRoleCode = table.Column<string>(type: "TEXT", nullable: false),
                    Length = table.Column<decimal>(type: "TEXT", nullable: false),
                    Width = table.Column<decimal>(type: "TEXT", nullable: false),
                    Height = table.Column<decimal>(type: "TEXT", nullable: false),
                    LengthUnitCode = table.Column<string>(type: "TEXT", nullable: false),
                    GrossWeight = table.Column<decimal>(type: "TEXT", nullable: false),
                    NetWeight = table.Column<decimal>(type: "TEXT", nullable: false),
                    WeightUnitCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_pack_levels", x => new { x.ItemId, x.LevelRoleCode });
                    table.ForeignKey(
                        name: "FK_pim_pack_levels_pim_items_ItemId",
                        column: x => x.ItemId,
                        principalTable: "pim_items",
                        principalColumn: "Id",
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_pim_pack_levels_pim_pack_level_roles_LevelRoleCode",
                        column: x => x.LevelRoleCode,
                        principalTable: "pim_pack_level_roles",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_pack_levels_pim_units_of_measure_LengthUnitCode",
                        column: x => x.LengthUnitCode,
                        principalTable: "pim_units_of_measure",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_pack_levels_pim_units_of_measure_WeightUnitCode",
                        column: x => x.WeightUnitCode,
                        principalTable: "pim_units_of_measure",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_pack_level_contents",
                columns: table => new
                {
                    ItemId = table.Column<Guid>(type: "TEXT", nullable: false),
                    LevelRoleCode = table.Column<string>(type: "TEXT", nullable: false),
                    ContainedLevelRoleCode = table.Column<string>(type: "TEXT", nullable: false),
                    Quantity = table.Column<decimal>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_pack_level_contents", x => new { x.ItemId, x.LevelRoleCode });
                    table.ForeignKey(
                        name: "FK_pim_pack_level_contents_pim_contents_rules_LevelRoleCode_ContainedLevelRoleCode",
                        columns: x => new { x.LevelRoleCode, x.ContainedLevelRoleCode },
                        principalTable: "pim_contents_rules",
                        principalColumns: new[] { "LevelRoleCode", "ContainedLevelRoleCode" },
                        onDelete: ReferentialAction.Restrict);
                    table.ForeignKey(
                        name: "FK_pim_pack_level_contents_pim_pack_levels_ItemId_ContainedLevelRoleCode",
                        columns: x => new { x.ItemId, x.ContainedLevelRoleCode },
                        principalTable: "pim_pack_levels",
                        principalColumns: new[] { "ItemId", "LevelRoleCode" });
                    table.ForeignKey(
                        name: "FK_pim_pack_level_contents_pim_pack_levels_ItemId_LevelRoleCode",
                        columns: x => new { x.ItemId, x.LevelRoleCode },
                        principalTable: "pim_pack_levels",
                        principalColumns: new[] { "ItemId", "LevelRoleCode" },
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "pim_pack_level_gtins",
                columns: table => new
                {
                    ItemId = table.Column<Guid>(type: "TEXT", nullable: false),
                    LevelRoleCode = table.Column<string>(type: "TEXT", nullable: false),
                    Gtin = table.Column<string>(type: "TEXT", fixedLength: true, maxLength: 14, nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_pack_level_gtins", x => new { x.ItemId, x.LevelRoleCode });
                    table.CheckConstraint("CK_pim_pack_level_gtins_Gtin", "length(\"Gtin\") = 14");
                    table.ForeignKey(
                        name: "FK_pim_pack_level_gtins_pim_pack_levels_ItemId_LevelRoleCode",
                        columns: x => new { x.ItemId, x.LevelRoleCode },
                        principalTable: "pim_pack_levels",
                        principalColumns: new[] { "ItemId", "LevelRoleCode" },
                        onDelete: ReferentialAction.Cascade);
                });

            migrationBuilder.CreateTable(
                name: "pim_pack_level_package_types",
                columns: table => new
                {
                    ItemId = table.Column<Guid>(type: "TEXT", nullable: false),
                    LevelRoleCode = table.Column<string>(type: "TEXT", nullable: false),
                    PackageTypeCode = table.Column<string>(type: "TEXT", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_pack_level_package_types", x => new { x.ItemId, x.LevelRoleCode });
                    table.ForeignKey(
                        name: "FK_pim_pack_level_package_types_pim_pack_levels_ItemId_LevelRoleCode",
                        columns: x => new { x.ItemId, x.LevelRoleCode },
                        principalTable: "pim_pack_levels",
                        principalColumns: new[] { "ItemId", "LevelRoleCode" },
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_pim_pack_level_package_types_pim_package_types_PackageTypeCode",
                        column: x => x.PackageTypeCode,
                        principalTable: "pim_package_types",
                        principalColumn: "Code",
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.CreateTable(
                name: "pim_pallet_configs",
                columns: table => new
                {
                    ItemId = table.Column<Guid>(type: "TEXT", nullable: false),
                    LevelRoleCode = table.Column<string>(type: "TEXT", nullable: false),
                    ContainedLevelRoleCode = table.Column<string>(type: "TEXT", nullable: false),
                    Ti = table.Column<int>(type: "INTEGER", nullable: false),
                    Hi = table.Column<int>(type: "INTEGER", nullable: false)
                },
                constraints: table =>
                {
                    table.PrimaryKey("PK_pim_pallet_configs", x => new { x.ItemId, x.LevelRoleCode });
                    table.CheckConstraint("CK_pim_pallet_configs_Hi", "\"Hi\" > 0");
                    table.CheckConstraint("CK_pim_pallet_configs_Ti", "\"Ti\" > 0");
                    table.ForeignKey(
                        name: "FK_pim_pallet_configs_pim_pack_levels_ItemId_ContainedLevelRoleCode",
                        columns: x => new { x.ItemId, x.ContainedLevelRoleCode },
                        principalTable: "pim_pack_levels",
                        principalColumns: new[] { "ItemId", "LevelRoleCode" });
                    table.ForeignKey(
                        name: "FK_pim_pallet_configs_pim_pack_levels_ItemId_LevelRoleCode",
                        columns: x => new { x.ItemId, x.LevelRoleCode },
                        principalTable: "pim_pack_levels",
                        principalColumns: new[] { "ItemId", "LevelRoleCode" },
                        onDelete: ReferentialAction.Cascade);
                    table.ForeignKey(
                        name: "FK_pim_pallet_configs_pim_pallet_config_rules_LevelRoleCode_ContainedLevelRoleCode",
                        columns: x => new { x.LevelRoleCode, x.ContainedLevelRoleCode },
                        principalTable: "pim_pallet_config_rules",
                        principalColumns: new[] { "LevelRoleCode", "ContainedLevelRoleCode" },
                        onDelete: ReferentialAction.Restrict);
                });

            migrationBuilder.InsertData(
                table: "pim_channels",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "DEFAULT", "Default" },
                    { "EDI", "EDI documents" }
                });

            migrationBuilder.InsertData(
                table: "pim_code_schemes",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "GS1_GDSN_TIUD", "GS1 GDSN trade item unit descriptor code" },
                    { "X12", "ASC X12 unit or basis for measurement code (element 355)" }
                });

            migrationBuilder.InsertData(
                table: "pim_locales",
                columns: new[] { "Code", "Name" },
                values: new object[] { "en-US", "English (United States)" });

            migrationBuilder.InsertData(
                table: "pim_measure_dimensions",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "COUNT", "Count" },
                    { "LENGTH", "Length" },
                    { "MASS", "Mass" }
                });

            migrationBuilder.InsertData(
                table: "pim_pack_level_roles",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "BASE", "Base unit or each" },
                    { "CASE", "Case" },
                    { "DISPLAY_READY_PALLET", "Display ready pallet" },
                    { "DISPLAY_SHIPPER", "Display shipper" },
                    { "INNER", "Inner pack" },
                    { "PALLET", "Pallet" },
                    { "TRANSPORT_LOAD", "Transport load" }
                });

            migrationBuilder.InsertData(
                table: "pim_package_types",
                columns: new[] { "Code", "Name" },
                values: new object[,]
                {
                    { "XCS", "Case" },
                    { "XPK", "Package" },
                    { "XPX", "Pallet" }
                });

            migrationBuilder.InsertData(
                table: "pim_contents_roles",
                column: "LevelRoleCode",
                values: new object[]
                {
                    "CASE",
                    "DISPLAY_SHIPPER",
                    "INNER",
                    "TRANSPORT_LOAD"
                });

            migrationBuilder.InsertData(
                table: "pim_external_level_role_codes",
                columns: new[] { "ExternalCode", "SchemeCode", "SchemeVersion", "InternalCode" },
                values: new object[,]
                {
                    { "BASE_UNIT_OR_EACH", "GS1_GDSN_TIUD", "3.1.39", "BASE" },
                    { "CASE", "GS1_GDSN_TIUD", "3.1.39", "CASE" },
                    { "DISPLAY_SHIPPER", "GS1_GDSN_TIUD", "3.1.39", "DISPLAY_SHIPPER" },
                    { "MIXED_MODULE", "GS1_GDSN_TIUD", "3.1.39", "DISPLAY_READY_PALLET" },
                    { "PACK_OR_INNER_PACK", "GS1_GDSN_TIUD", "3.1.39", "INNER" },
                    { "PALLET", "GS1_GDSN_TIUD", "3.1.39", "PALLET" },
                    { "TRANSPORT_LOAD", "GS1_GDSN_TIUD", "3.1.39", "TRANSPORT_LOAD" }
                });

            migrationBuilder.InsertData(
                table: "pim_external_package_type_codes",
                columns: new[] { "ExternalCode", "SchemeCode", "SchemeVersion", "InternalCode" },
                values: new object[,]
                {
                    { "CA", "X12", "005010", "XCS" },
                    { "IG", "X12", "005010", "XPK" },
                    { "PL", "X12", "005010", "XPX" }
                });

            migrationBuilder.InsertData(
                table: "pim_pallet_config_roles",
                column: "LevelRoleCode",
                values: new object[]
                {
                    "DISPLAY_READY_PALLET",
                    "PALLET"
                });

            migrationBuilder.InsertData(
                table: "pim_units_of_measure",
                columns: new[] { "Code", "DimensionCode", "Name" },
                values: new object[,]
                {
                    { "CMT", "LENGTH", "centimetre" },
                    { "EA", "COUNT", "each" },
                    { "FOT", "LENGTH", "foot" },
                    { "GRM", "MASS", "gram" },
                    { "INH", "LENGTH", "inch" },
                    { "KGM", "MASS", "kilogram" },
                    { "LBR", "MASS", "pound" },
                    { "MMT", "LENGTH", "millimetre" },
                    { "MTR", "LENGTH", "metre" },
                    { "ONZ", "MASS", "ounce (avoirdupois)" }
                });

            migrationBuilder.InsertData(
                table: "pim_contents_rules",
                columns: new[] { "ContainedLevelRoleCode", "LevelRoleCode" },
                values: new object[,]
                {
                    { "BASE", "CASE" },
                    { "INNER", "CASE" },
                    { "BASE", "DISPLAY_SHIPPER" },
                    { "CASE", "DISPLAY_SHIPPER" },
                    { "BASE", "INNER" },
                    { "DISPLAY_READY_PALLET", "TRANSPORT_LOAD" },
                    { "PALLET", "TRANSPORT_LOAD" }
                });

            migrationBuilder.InsertData(
                table: "pim_external_level_role_outbound",
                columns: new[] { "InternalCode", "SchemeCode", "SchemeVersion", "ExternalCode" },
                values: new object[,]
                {
                    { "BASE", "GS1_GDSN_TIUD", "3.1.39", "BASE_UNIT_OR_EACH" },
                    { "CASE", "GS1_GDSN_TIUD", "3.1.39", "CASE" },
                    { "DISPLAY_READY_PALLET", "GS1_GDSN_TIUD", "3.1.39", "MIXED_MODULE" },
                    { "DISPLAY_SHIPPER", "GS1_GDSN_TIUD", "3.1.39", "DISPLAY_SHIPPER" },
                    { "INNER", "GS1_GDSN_TIUD", "3.1.39", "PACK_OR_INNER_PACK" },
                    { "PALLET", "GS1_GDSN_TIUD", "3.1.39", "PALLET" },
                    { "TRANSPORT_LOAD", "GS1_GDSN_TIUD", "3.1.39", "TRANSPORT_LOAD" }
                });

            migrationBuilder.InsertData(
                table: "pim_external_package_type_outbound",
                columns: new[] { "InternalCode", "SchemeCode", "SchemeVersion", "ExternalCode" },
                values: new object[,]
                {
                    { "XCS", "X12", "005010", "CA" },
                    { "XPK", "X12", "005010", "IG" },
                    { "XPX", "X12", "005010", "PL" }
                });

            migrationBuilder.InsertData(
                table: "pim_external_unit_codes",
                columns: new[] { "ExternalCode", "SchemeCode", "SchemeVersion", "InternalCode" },
                values: new object[,]
                {
                    { "CM", "X12", "005010", "CMT" },
                    { "EA", "X12", "005010", "EA" },
                    { "FT", "X12", "005010", "FOT" },
                    { "GR", "X12", "005010", "GRM" },
                    { "IN", "X12", "005010", "INH" },
                    { "KG", "X12", "005010", "KGM" },
                    { "LB", "X12", "005010", "LBR" },
                    { "MM", "X12", "005010", "MMT" },
                    { "MR", "X12", "005010", "MTR" },
                    { "OZ", "X12", "005010", "ONZ" }
                });

            migrationBuilder.InsertData(
                table: "pim_items",
                columns: new[] { "Id", "BaseUnitCode", "Sku" },
                values: new object[,]
                {
                    { new Guid("01a24380-2000-7000-8000-000000000001"), "EA", "HK-1001" },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "EA", "HK-1002" },
                    { new Guid("01a24380-2000-7000-8000-000000000003"), "EA", "HK-1003" },
                    { new Guid("01a24380-2000-7000-8000-000000000004"), "EA", "HK-1004" },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "EA", "HK-1005" },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "EA", "MRO-2001" },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "EA", "MRO-2002" },
                    { new Guid("01a24380-2000-7000-8000-000000000008"), "EA", "MRO-2003" },
                    { new Guid("01a24380-2000-7000-8000-000000000009"), "EA", "MRO-2004" },
                    { new Guid("01a24380-2000-7000-8000-00000000000a"), "EA", "MRO-2005" },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "EA", "FB-3001" },
                    { new Guid("01a24380-2000-7000-8000-00000000000c"), "EA", "FB-3002" },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "EA", "FB-3003" },
                    { new Guid("01a24380-2000-7000-8000-00000000000e"), "EA", "FB-3004" },
                    { new Guid("01a24380-2000-7000-8000-00000000000f"), "EA", "FB-3005" },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "EA", "HP-4001" },
                    { new Guid("01a24380-2000-7000-8000-000000000011"), "EA", "HP-4002" },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "EA", "HP-4003" },
                    { new Guid("01a24380-2000-7000-8000-000000000013"), "EA", "HP-4004" },
                    { new Guid("01a24380-2000-7000-8000-000000000014"), "EA", "HP-4005" }
                });

            migrationBuilder.InsertData(
                table: "pim_pallet_config_rules",
                columns: new[] { "ContainedLevelRoleCode", "LevelRoleCode" },
                values: new object[,]
                {
                    { "CASE", "DISPLAY_READY_PALLET" },
                    { "BASE", "PALLET" },
                    { "CASE", "PALLET" },
                    { "INNER", "PALLET" }
                });

            migrationBuilder.InsertData(
                table: "pim_external_unit_outbound",
                columns: new[] { "InternalCode", "SchemeCode", "SchemeVersion", "ExternalCode" },
                values: new object[,]
                {
                    { "CMT", "X12", "005010", "CM" },
                    { "EA", "X12", "005010", "EA" },
                    { "FOT", "X12", "005010", "FT" },
                    { "GRM", "X12", "005010", "GR" },
                    { "INH", "X12", "005010", "IN" },
                    { "KGM", "X12", "005010", "KG" },
                    { "LBR", "X12", "005010", "LB" },
                    { "MMT", "X12", "005010", "MM" },
                    { "MTR", "X12", "005010", "MR" },
                    { "ONZ", "X12", "005010", "OZ" }
                });

            migrationBuilder.InsertData(
                table: "pim_item_descriptions",
                columns: new[] { "ChannelCode", "ItemId", "LocaleCode", "Text" },
                values: new object[,]
                {
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000001"), "en-US", "Stoneware Dinner Plate, 10.5 in, White" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000002"), "en-US", "Bamboo Cooking Spoon, 12 in" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000003"), "en-US", "Glass Storage Jar with Lid, 1 L" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000004"), "en-US", "Enameled Cast Iron Dutch Oven, 5.5 qt" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000005"), "en-US", "Paper Baking Cup, Standard Size" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000006"), "en-US", "Hex Cap Screw, M8 x 30 mm, Zinc Plated" },
                    { "EDI", new Guid("01a24380-2000-7000-8000-000000000006"), "en-US", "HEX CAP SCREW M8X30 ZN" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000007"), "en-US", "Nitrile Work Gloves, Size L, Pair" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000008"), "en-US", "Safety Glasses, Clear Lens, Anti-Fog" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000009"), "en-US", "Lithium Grease Cartridge, 14 oz" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-00000000000a"), "en-US", "Adjustable Pipe Wrench, 18 in" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-00000000000b"), "en-US", "Sparkling Water, Lime, 12 fl oz Can" },
                    { "EDI", new Guid("01a24380-2000-7000-8000-00000000000b"), "en-US", "SPARKLING WATER LIME 12OZ CAN" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-00000000000c"), "en-US", "Rolled Oats, 18 oz Canister" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-00000000000d"), "en-US", "Clover Honey Stick, 5 g" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-00000000000e"), "en-US", "Extra Virgin Olive Oil, 1 L Bottle" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-00000000000f"), "en-US", "Whole Bean Coffee, Medium Roast, 5 lb Bag" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000010"), "en-US", "Adhesive Bandage, 1 x 3 in" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000011"), "en-US", "Liquid Hand Soap, Unscented, 12 fl oz" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000012"), "en-US", "Lip Balm, Original, 0.15 oz" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000013"), "en-US", "Digital Oral Thermometer" },
                    { "DEFAULT", new Guid("01a24380-2000-7000-8000-000000000014"), "en-US", "Folding Walking Cane, Adjustable" }
                });

            migrationBuilder.InsertData(
                table: "pim_pack_levels",
                columns: new[] { "ItemId", "LevelRoleCode", "GrossWeight", "Height", "Length", "LengthUnitCode", "NetWeight", "WeightUnitCode", "Width" },
                values: new object[,]
                {
                    { new Guid("01a24380-2000-7000-8000-000000000001"), "BASE", 1.65m, 1.1m, 10.5m, "INH", 1.55m, "LBR", 10.5m },
                    { new Guid("01a24380-2000-7000-8000-000000000001"), "CASE", 21.00m, 13.5m, 11.5m, "INH", 18.60m, "LBR", 11.5m },
                    { new Guid("01a24380-2000-7000-8000-000000000001"), "PALLET", 1053.00m, 60m, 48m, "INH", 892.80m, "LBR", 40m },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "BASE", 48m, 1.2m, 30.5m, "CMT", 45m, "GRM", 6.0m },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "CASE", 1550m, 10m, 33m, "CMT", 1080m, "GRM", 28m },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "INNER", 300m, 4m, 31m, "CMT", 270m, "GRM", 13m },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "PALLET", 248200m, 135m, 120m, "CMT", 155520m, "GRM", 100m },
                    { new Guid("01a24380-2000-7000-8000-000000000003"), "BASE", 0.62m, 160m, 110m, "MMT", 0.55m, "KGM", 110m },
                    { new Guid("01a24380-2000-7000-8000-000000000003"), "CASE", 4.07m, 170m, 345m, "MMT", 3.30m, "KGM", 230m },
                    { new Guid("01a24380-2000-7000-8000-000000000004"), "BASE", 14.2m, 6.5m, 13.0m, "INH", 13.1m, "LBR", 11.0m },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "BASE", 1.2m, 3.0m, 7.0m, "CMT", 1.1m, "GRM", 7.0m },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "CASE", 1460.0m, 10m, 39m, "CMT", 1100.0m, "GRM", 16m },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "INNER", 128.0m, 9m, 7.5m, "CMT", 110.0m, "GRM", 7.5m },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "PALLET", 287800.0m, 115m, 120m, "CMT", 198000.0m, "GRM", 100m },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "BASE", 15.8m, 35m, 13m, "MMT", 15.8m, "GRM", 13m },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "CASE", 16300.0m, 130m, 320m, "MMT", 15800.0m, "GRM", 210m },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "INNER", 1600.0m, 60m, 150m, "MMT", 1580.0m, "GRM", 100m },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "PALLET", 1589800.0m, 930m, 1200m, "MMT", 1516800.0m, "GRM", 1000m },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "BASE", 0.12m, 0.5m, 10m, "INH", 0.11m, "LBR", 5m },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "CASE", 10.04m, 9m, 17m, "INH", 7.92m, "LBR", 11.5m },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "INNER", 1.49m, 4m, 10.5m, "INH", 1.32m, "LBR", 5.5m },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "PALLET", 587.16m, 60m, 48m, "INH", 427.68m, "LBR", 40m },
                    { new Guid("01a24380-2000-7000-8000-000000000008"), "BASE", 0.045m, 5m, 16m, "CMT", 0.032m, "KGM", 6m },
                    { new Guid("01a24380-2000-7000-8000-000000000008"), "CASE", 0.790m, 11m, 33m, "CMT", 0.384m, "KGM", 17m },
                    { new Guid("01a24380-2000-7000-8000-000000000008"), "PALLET", 183.000m, 125m, 120m, "CMT", 76.800m, "KGM", 100m },
                    { new Guid("01a24380-2000-7000-8000-000000000009"), "BASE", 15.5m, 2.0m, 9.0m, "INH", 14.0m, "ONZ", 2.0m },
                    { new Guid("01a24380-2000-7000-8000-000000000009"), "CASE", 164.0m, 4.5m, 10.5m, "INH", 140.0m, "ONZ", 9.0m },
                    { new Guid("01a24380-2000-7000-8000-00000000000a"), "BASE", 5.6m, 1.5m, 18m, "INH", 5.4m, "LBR", 5.5m },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "BASE", 0.82m, 4.8m, 2.6m, "INH", 0.78m, "LBR", 2.6m },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "CASE", 20.42m, 5.0m, 16.2m, "INH", 18.72m, "LBR", 10.9m },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "INNER", 4.98m, 4.9m, 8.0m, "INH", 4.68m, "LBR", 5.4m },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "PALLET", 2087.00m, 56m, 48m, "INH", 1872.00m, "LBR", 40m },
                    { new Guid("01a24380-2000-7000-8000-00000000000c"), "BASE", 1.25m, 7.5m, 4.0m, "INH", 1.125m, "LBR", 4.0m },
                    { new Guid("01a24380-2000-7000-8000-00000000000c"), "CASE", 16.00m, 7.75m, 16.5m, "INH", 13.500m, "LBR", 12.5m },
                    { new Guid("01a24380-2000-7000-8000-00000000000c"), "PALLET", 941.00m, 60.25m, 48m, "INH", 756.000m, "LBR", 40m },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "BASE", 5.4m, 7m, 190m, "MMT", 5.0m, "GRM", 7m },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "CASE", 5800.0m, 130m, 410m, "MMT", 5000.0m, "GRM", 210m },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "INNER", 555.0m, 60m, 200m, "MMT", 500.0m, "GRM", 80m },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "PALLET", 581800.0m, 1190m, 1200m, "MMT", 480000.0m, "GRM", 1000m },
                    { new Guid("01a24380-2000-7000-8000-00000000000e"), "BASE", 1.45m, 29m, 8.5m, "CMT", 0.92m, "KGM", 8.5m },
                    { new Guid("01a24380-2000-7000-8000-00000000000e"), "CASE", 9.10m, 30.5m, 27m, "CMT", 5.52m, "KGM", 18m },
                    { new Guid("01a24380-2000-7000-8000-00000000000f"), "BASE", 5.15m, 15m, 10m, "INH", 5.0m, "LBR", 6m },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "BASE", 0.035m, 0.05m, 3.0m, "INH", 0.03m, "ONZ", 1.0m },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "CASE", 62.000m, 7m, 18m, "INH", 30.00m, "ONZ", 9m },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "INNER", 5.000m, 3.0m, 4.5m, "INH", 3.00m, "ONZ", 3.5m },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "PALLET", 11136.000m, 55m, 48m, "INH", 5040.00m, "ONZ", 40m },
                    { new Guid("01a24380-2000-7000-8000-000000000011"), "BASE", 0.85m, 7.5m, 3.0m, "INH", 0.78m, "LBR", 2.0m },
                    { new Guid("01a24380-2000-7000-8000-000000000011"), "CASE", 11.00m, 8.0m, 12.5m, "INH", 9.36m, "LBR", 8.5m },
                    { new Guid("01a24380-2000-7000-8000-000000000011"), "PALLET", 1101.00m, 54m, 48m, "INH", 898.56m, "LBR", 40m },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "BASE", 8m, 16m, 68m, "MMT", 4.25m, "GRM", 16m },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "CASE", 552m, 80m, 210m, "MMT", 204.00m, "GRM", 150m },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "INNER", 54m, 18m, 100m, "MMT", 25.50m, "GRM", 70m },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "PALLET", 263464m, 1110m, 1200m, "MMT", 88128.00m, "GRM", 1000m },
                    { new Guid("01a24380-2000-7000-8000-000000000013"), "BASE", 30m, 2m, 13m, "CMT", 18m, "GRM", 4m },
                    { new Guid("01a24380-2000-7000-8000-000000000013"), "CASE", 940m, 13m, 28m, "CMT", 432m, "GRM", 17m },
                    { new Guid("01a24380-2000-7000-8000-000000000014"), "BASE", 1.1m, 3m, 13m, "INH", 0.95m, "LBR", 3m }
                });

            migrationBuilder.InsertData(
                table: "pim_pack_level_contents",
                columns: new[] { "ItemId", "LevelRoleCode", "ContainedLevelRoleCode", "Quantity" },
                values: new object[,]
                {
                    { new Guid("01a24380-2000-7000-8000-000000000001"), "CASE", "BASE", 12m },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "CASE", "INNER", 4m },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "INNER", "BASE", 6m },
                    { new Guid("01a24380-2000-7000-8000-000000000003"), "CASE", "BASE", 6m },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "CASE", "INNER", 10m },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "INNER", "BASE", 100m },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "CASE", "INNER", 10m },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "INNER", "BASE", 100m },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "CASE", "INNER", 6m },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "INNER", "BASE", 12m },
                    { new Guid("01a24380-2000-7000-8000-000000000008"), "CASE", "BASE", 12m },
                    { new Guid("01a24380-2000-7000-8000-000000000009"), "CASE", "BASE", 10m },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "CASE", "INNER", 4m },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "INNER", "BASE", 6m },
                    { new Guid("01a24380-2000-7000-8000-00000000000c"), "CASE", "BASE", 12m },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "CASE", "INNER", 10m },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "INNER", "BASE", 100m },
                    { new Guid("01a24380-2000-7000-8000-00000000000e"), "CASE", "BASE", 6m },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "CASE", "INNER", 10m },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "INNER", "BASE", 100m },
                    { new Guid("01a24380-2000-7000-8000-000000000011"), "CASE", "BASE", 12m },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "CASE", "INNER", 8m },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "INNER", "BASE", 6m },
                    { new Guid("01a24380-2000-7000-8000-000000000013"), "CASE", "BASE", 24m }
                });

            migrationBuilder.InsertData(
                table: "pim_pack_level_gtins",
                columns: new[] { "ItemId", "LevelRoleCode", "Gtin" },
                values: new object[,]
                {
                    { new Guid("01a24380-2000-7000-8000-000000000001"), "BASE", "09521000000018" },
                    { new Guid("01a24380-2000-7000-8000-000000000001"), "CASE", "29521000000012" },
                    { new Guid("01a24380-2000-7000-8000-000000000001"), "PALLET", "39521000000019" },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "BASE", "09521000000025" },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "CASE", "29521000000029" },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "INNER", "19521000000022" },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "PALLET", "39521000000026" },
                    { new Guid("01a24380-2000-7000-8000-000000000003"), "BASE", "09521000000032" },
                    { new Guid("01a24380-2000-7000-8000-000000000003"), "CASE", "29521000000036" },
                    { new Guid("01a24380-2000-7000-8000-000000000004"), "BASE", "09521000000049" },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "BASE", "09521000000056" },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "CASE", "29521000000050" },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "INNER", "19521000000053" },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "PALLET", "39521000000057" },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "BASE", "09521000000063" },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "CASE", "29521000000067" },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "INNER", "19521000000060" },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "PALLET", "39521000000064" },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "BASE", "09521000000070" },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "CASE", "29521000000074" },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "INNER", "19521000000077" },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "PALLET", "39521000000071" },
                    { new Guid("01a24380-2000-7000-8000-000000000008"), "BASE", "09521000000087" },
                    { new Guid("01a24380-2000-7000-8000-000000000008"), "CASE", "29521000000081" },
                    { new Guid("01a24380-2000-7000-8000-000000000008"), "PALLET", "39521000000088" },
                    { new Guid("01a24380-2000-7000-8000-000000000009"), "BASE", "09521000000094" },
                    { new Guid("01a24380-2000-7000-8000-000000000009"), "CASE", "29521000000098" },
                    { new Guid("01a24380-2000-7000-8000-00000000000a"), "BASE", "09521000000100" },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "BASE", "09521000000117" },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "CASE", "29521000000111" },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "INNER", "19521000000114" },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "PALLET", "39521000000118" },
                    { new Guid("01a24380-2000-7000-8000-00000000000c"), "BASE", "09521000000124" },
                    { new Guid("01a24380-2000-7000-8000-00000000000c"), "CASE", "29521000000128" },
                    { new Guid("01a24380-2000-7000-8000-00000000000c"), "PALLET", "39521000000125" },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "BASE", "09521000000131" },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "CASE", "29521000000135" },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "INNER", "19521000000138" },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "PALLET", "39521000000132" },
                    { new Guid("01a24380-2000-7000-8000-00000000000e"), "BASE", "09521000000148" },
                    { new Guid("01a24380-2000-7000-8000-00000000000e"), "CASE", "29521000000142" },
                    { new Guid("01a24380-2000-7000-8000-00000000000f"), "BASE", "09521000000155" },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "BASE", "09521000000162" },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "CASE", "29521000000166" },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "INNER", "19521000000169" },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "PALLET", "39521000000163" },
                    { new Guid("01a24380-2000-7000-8000-000000000011"), "BASE", "09521000000179" },
                    { new Guid("01a24380-2000-7000-8000-000000000011"), "CASE", "29521000000173" },
                    { new Guid("01a24380-2000-7000-8000-000000000011"), "PALLET", "39521000000170" },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "BASE", "09521000000186" },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "CASE", "29521000000180" },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "INNER", "19521000000183" },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "PALLET", "39521000000187" },
                    { new Guid("01a24380-2000-7000-8000-000000000013"), "BASE", "09521000000193" },
                    { new Guid("01a24380-2000-7000-8000-000000000013"), "CASE", "29521000000197" },
                    { new Guid("01a24380-2000-7000-8000-000000000014"), "BASE", "09521000000209" }
                });

            migrationBuilder.InsertData(
                table: "pim_pack_level_package_types",
                columns: new[] { "ItemId", "LevelRoleCode", "PackageTypeCode" },
                values: new object[,]
                {
                    { new Guid("01a24380-2000-7000-8000-000000000001"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-000000000001"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "INNER", "XPK" },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-000000000003"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "INNER", "XPK" },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "INNER", "XPK" },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "INNER", "XPK" },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-000000000008"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-000000000008"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-000000000009"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "INNER", "XPK" },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-00000000000c"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-00000000000c"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "INNER", "XPK" },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-00000000000e"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "INNER", "XPK" },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-000000000011"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-000000000011"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "CASE", "XCS" },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "INNER", "XPK" },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "PALLET", "XPX" },
                    { new Guid("01a24380-2000-7000-8000-000000000013"), "CASE", "XCS" }
                });

            migrationBuilder.InsertData(
                table: "pim_pallet_configs",
                columns: new[] { "ItemId", "LevelRoleCode", "ContainedLevelRoleCode", "Hi", "Ti" },
                values: new object[,]
                {
                    { new Guid("01a24380-2000-7000-8000-000000000001"), "PALLET", "CASE", 4, 12 },
                    { new Guid("01a24380-2000-7000-8000-000000000002"), "PALLET", "CASE", 12, 12 },
                    { new Guid("01a24380-2000-7000-8000-000000000005"), "PALLET", "CASE", 10, 18 },
                    { new Guid("01a24380-2000-7000-8000-000000000006"), "PALLET", "CASE", 6, 16 },
                    { new Guid("01a24380-2000-7000-8000-000000000007"), "PALLET", "CASE", 6, 9 },
                    { new Guid("01a24380-2000-7000-8000-000000000008"), "PALLET", "CASE", 10, 20 },
                    { new Guid("01a24380-2000-7000-8000-00000000000b"), "PALLET", "CASE", 10, 10 },
                    { new Guid("01a24380-2000-7000-8000-00000000000c"), "PALLET", "CASE", 7, 8 },
                    { new Guid("01a24380-2000-7000-8000-00000000000d"), "PALLET", "CASE", 8, 12 },
                    { new Guid("01a24380-2000-7000-8000-000000000010"), "PALLET", "CASE", 7, 24 },
                    { new Guid("01a24380-2000-7000-8000-000000000011"), "PALLET", "CASE", 6, 16 },
                    { new Guid("01a24380-2000-7000-8000-000000000012"), "PALLET", "CASE", 12, 36 }
                });

            migrationBuilder.CreateIndex(
                name: "IX_pim_contents_rules_ContainedLevelRoleCode",
                table: "pim_contents_rules",
                column: "ContainedLevelRoleCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_external_level_role_codes_InternalCode",
                table: "pim_external_level_role_codes",
                column: "InternalCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_external_level_role_outbound_InternalCode",
                table: "pim_external_level_role_outbound",
                column: "InternalCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_external_level_role_outbound_SchemeCode_SchemeVersion_ExternalCode",
                table: "pim_external_level_role_outbound",
                columns: new[] { "SchemeCode", "SchemeVersion", "ExternalCode" },
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_pim_external_package_type_codes_InternalCode",
                table: "pim_external_package_type_codes",
                column: "InternalCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_external_package_type_outbound_InternalCode",
                table: "pim_external_package_type_outbound",
                column: "InternalCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_external_package_type_outbound_SchemeCode_SchemeVersion_ExternalCode",
                table: "pim_external_package_type_outbound",
                columns: new[] { "SchemeCode", "SchemeVersion", "ExternalCode" },
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_pim_external_unit_codes_InternalCode",
                table: "pim_external_unit_codes",
                column: "InternalCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_external_unit_outbound_InternalCode",
                table: "pim_external_unit_outbound",
                column: "InternalCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_external_unit_outbound_SchemeCode_SchemeVersion_ExternalCode",
                table: "pim_external_unit_outbound",
                columns: new[] { "SchemeCode", "SchemeVersion", "ExternalCode" },
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_pim_item_descriptions_ChannelCode",
                table: "pim_item_descriptions",
                column: "ChannelCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_item_descriptions_LocaleCode",
                table: "pim_item_descriptions",
                column: "LocaleCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_items_BaseUnitCode",
                table: "pim_items",
                column: "BaseUnitCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_items_Sku",
                table: "pim_items",
                column: "Sku",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_pim_pack_level_contents_ItemId_ContainedLevelRoleCode",
                table: "pim_pack_level_contents",
                columns: new[] { "ItemId", "ContainedLevelRoleCode" });

            migrationBuilder.CreateIndex(
                name: "IX_pim_pack_level_contents_LevelRoleCode_ContainedLevelRoleCode",
                table: "pim_pack_level_contents",
                columns: new[] { "LevelRoleCode", "ContainedLevelRoleCode" });

            migrationBuilder.CreateIndex(
                name: "IX_pim_pack_level_gtins_Gtin",
                table: "pim_pack_level_gtins",
                column: "Gtin",
                unique: true);

            migrationBuilder.CreateIndex(
                name: "IX_pim_pack_level_package_types_PackageTypeCode",
                table: "pim_pack_level_package_types",
                column: "PackageTypeCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_pack_levels_LengthUnitCode",
                table: "pim_pack_levels",
                column: "LengthUnitCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_pack_levels_LevelRoleCode",
                table: "pim_pack_levels",
                column: "LevelRoleCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_pack_levels_WeightUnitCode",
                table: "pim_pack_levels",
                column: "WeightUnitCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_pallet_config_rules_ContainedLevelRoleCode",
                table: "pim_pallet_config_rules",
                column: "ContainedLevelRoleCode");

            migrationBuilder.CreateIndex(
                name: "IX_pim_pallet_configs_ItemId_ContainedLevelRoleCode",
                table: "pim_pallet_configs",
                columns: new[] { "ItemId", "ContainedLevelRoleCode" });

            migrationBuilder.CreateIndex(
                name: "IX_pim_pallet_configs_LevelRoleCode_ContainedLevelRoleCode",
                table: "pim_pallet_configs",
                columns: new[] { "LevelRoleCode", "ContainedLevelRoleCode" });

            migrationBuilder.CreateIndex(
                name: "IX_pim_units_of_measure_DimensionCode",
                table: "pim_units_of_measure",
                column: "DimensionCode");
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropTable(
                name: "pim_change_keys");

            migrationBuilder.DropTable(
                name: "pim_change_new_values");

            migrationBuilder.DropTable(
                name: "pim_change_old_values");

            migrationBuilder.DropTable(
                name: "pim_external_level_role_outbound");

            migrationBuilder.DropTable(
                name: "pim_external_package_type_outbound");

            migrationBuilder.DropTable(
                name: "pim_external_unit_outbound");

            migrationBuilder.DropTable(
                name: "pim_item_descriptions");

            migrationBuilder.DropTable(
                name: "pim_pack_level_contents");

            migrationBuilder.DropTable(
                name: "pim_pack_level_gtins");

            migrationBuilder.DropTable(
                name: "pim_pack_level_package_types");

            migrationBuilder.DropTable(
                name: "pim_pallet_configs");

            migrationBuilder.DropTable(
                name: "pim_change_columns");

            migrationBuilder.DropTable(
                name: "pim_external_level_role_codes");

            migrationBuilder.DropTable(
                name: "pim_external_package_type_codes");

            migrationBuilder.DropTable(
                name: "pim_external_unit_codes");

            migrationBuilder.DropTable(
                name: "pim_channels");

            migrationBuilder.DropTable(
                name: "pim_locales");

            migrationBuilder.DropTable(
                name: "pim_contents_rules");

            migrationBuilder.DropTable(
                name: "pim_pack_levels");

            migrationBuilder.DropTable(
                name: "pim_pallet_config_rules");

            migrationBuilder.DropTable(
                name: "pim_changes");

            migrationBuilder.DropTable(
                name: "pim_package_types");

            migrationBuilder.DropTable(
                name: "pim_code_schemes");

            migrationBuilder.DropTable(
                name: "pim_contents_roles");

            migrationBuilder.DropTable(
                name: "pim_items");

            migrationBuilder.DropTable(
                name: "pim_pallet_config_roles");

            migrationBuilder.DropTable(
                name: "pim_change_sets");

            migrationBuilder.DropTable(
                name: "pim_units_of_measure");

            migrationBuilder.DropTable(
                name: "pim_pack_level_roles");

            migrationBuilder.DropTable(
                name: "pim_measure_dimensions");
        }
    }
}
