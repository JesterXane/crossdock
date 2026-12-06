namespace Crossdock.Infrastructure.ChangeLog;

// The change log is normalized: one row per change set, per changed row, per key column and per changed column.
// A null old or new value is stored as an absent row, so no column is nullable.

/// <summary>One SaveChanges call: who, when and the correlation ID.</summary>
public sealed class ChangeSet
{
    public Guid Id { get; set; }
    public string Actor { get; set; } = "";
    public DateTime OccurredAtUtc { get; set; }
    public string CorrelationId { get; set; } = "";
}

/// <summary>One inserted, updated or deleted row, numbered within its change set.</summary>
public sealed class Change
{
    public Guid ChangeSetId { get; set; }
    public int Seq { get; set; }
    public string TableName { get; set; } = "";

    /// <summary>I (insert), U (update) or D (delete).</summary>
    public string Operation { get; set; } = "";
}

/// <summary>One primary key column of the changed row and its value.</summary>
public sealed class ChangeKey
{
    public Guid ChangeSetId { get; set; }
    public int Seq { get; set; }
    public string KeyColumn { get; set; } = "";
    public string KeyValue { get; set; } = "";
}

/// <summary>One column touched by the change.</summary>
public sealed class ChangeColumn
{
    public Guid ChangeSetId { get; set; }
    public int Seq { get; set; }
    public string Column { get; set; } = "";
}

/// <summary>The value a column had before an update or delete. Absent when it was null.</summary>
public sealed class ChangeOldValue
{
    public Guid ChangeSetId { get; set; }
    public int Seq { get; set; }
    public string Column { get; set; } = "";
    public string OldValue { get; set; } = "";
}

/// <summary>The value a column has after an insert or update. Absent when it is null.</summary>
public sealed class ChangeNewValue
{
    public Guid ChangeSetId { get; set; }
    public int Seq { get; set; }
    public string Column { get; set; } = "";
    public string NewValue { get; set; } = "";
}

public static class ChangeOperations
{
    public const string Insert = "I";
    public const string Update = "U";
    public const string Delete = "D";
}
