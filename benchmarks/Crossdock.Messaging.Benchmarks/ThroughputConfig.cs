using System.Globalization;
using BenchmarkDotNet.Columns;
using BenchmarkDotNet.Configs;
using BenchmarkDotNet.Reports;
using BenchmarkDotNet.Running;

namespace Crossdock.Messaging.Benchmarks;

/// <summary>Adds records/s and payload MB/s, computed from the mean time of an operation that moves 100,000 records.</summary>
public sealed class ThroughputConfig : ManualConfig
{
    public ThroughputConfig()
    {
        AddColumn(new ThroughputColumn("Records/s", bytes: false));
        AddColumn(new ThroughputColumn("Payload MB/s", bytes: true));
    }

    private sealed class ThroughputColumn(string name, bool bytes) : IColumn
    {
        public string Id => nameof(ThroughputColumn) + name;
        public string ColumnName => name;
        public bool AlwaysShow => true;
        public ColumnCategory Category => ColumnCategory.Custom;
        public int PriorityInCategory => bytes ? 1 : 0;
        public bool IsNumeric => true;
        public UnitType UnitType => UnitType.Dimensionless;
        public string Legend => bytes
            ? "Key and value bytes per second (8 + 100 per record), in MB (10^6)"
            : "Records per second, for the operations that move 100,000 records";

        public bool IsDefault(Summary summary, BenchmarkCase benchmarkCase) => false;

        public bool IsAvailable(Summary summary) => true;

        public string GetValue(Summary summary, BenchmarkCase benchmarkCase) => GetValue(summary, benchmarkCase, SummaryStyle.Default);

        public string GetValue(Summary summary, BenchmarkCase benchmarkCase, SummaryStyle style)
        {
            var report = summary[benchmarkCase];
            if (report?.ResultStatistics is null || !benchmarkCase.Descriptor.WorkloadMethod.Name.Contains("100k", StringComparison.Ordinal))
                return "-";
            var records = BenchmarkLogs.RecordsPerOperation / (report.ResultStatistics.Mean / 1e9);
            return bytes
                ? (records * (BenchmarkLogs.KeyBytes + BenchmarkLogs.ValueBytes) / 1e6).ToString("N1", CultureInfo.InvariantCulture)
                : records.ToString("N0", CultureInfo.InvariantCulture);
        }
    }
}
