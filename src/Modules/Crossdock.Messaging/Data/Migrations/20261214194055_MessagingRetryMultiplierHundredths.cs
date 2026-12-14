using Microsoft.EntityFrameworkCore.Migrations;

#nullable disable

namespace Crossdock.Messaging.Data.Migrations
{
    /// <summary>
    /// ARCH 13 (JAM-680, decision 31): the retry backoff multiplier becomes integer hundredths (2.0 is 200), so MSG 5's
    /// backoff is the shared integer one of Crossdock.Resilience; the check becomes 100 to 1,000. Schema only (decision
    /// 34): rule 6 allows no SQL in migrations and nothing is deployed, so a database that already has retry-policy rows
    /// is recreated instead of converted.
    /// </summary>
    public partial class MessagingRetryMultiplierHundredths : Migration
    {
        /// <inheritdoc />
        protected override void Up(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropCheckConstraint(
                name: "CK_messaging_subscription_retry_policies_BackoffMultiplier",
                table: "messaging_subscription_retry_policies");

            migrationBuilder.AlterColumn<int>(
                name: "BackoffMultiplier",
                table: "messaging_subscription_retry_policies",
                type: "INTEGER",
                nullable: false,
                oldClrType: typeof(double),
                oldType: "REAL");

            migrationBuilder.AddCheckConstraint(
                name: "CK_messaging_subscription_retry_policies_BackoffMultiplier",
                table: "messaging_subscription_retry_policies",
                sql: "\"BackoffMultiplier\" >= 100 AND \"BackoffMultiplier\" <= 1000");
        }

        /// <inheritdoc />
        protected override void Down(MigrationBuilder migrationBuilder)
        {
            migrationBuilder.DropCheckConstraint(
                name: "CK_messaging_subscription_retry_policies_BackoffMultiplier",
                table: "messaging_subscription_retry_policies");

            migrationBuilder.AlterColumn<double>(
                name: "BackoffMultiplier",
                table: "messaging_subscription_retry_policies",
                type: "REAL",
                nullable: false,
                oldClrType: typeof(int),
                oldType: "INTEGER");

            migrationBuilder.AddCheckConstraint(
                name: "CK_messaging_subscription_retry_policies_BackoffMultiplier",
                table: "messaging_subscription_retry_policies",
                sql: "\"BackoffMultiplier\" >= 1 AND \"BackoffMultiplier\" <= 10.0");
        }
    }
}
