namespace Crossdock.Infrastructure.ChangeLog;

/// <summary>Turns changed rows into normalized change-log entities for one change set. Used by the interceptor.</summary>
public sealed class ChangeLogBuilder(ChangeSet changeSet)
{
    private readonly List<Change> _changes = [];
    private readonly List<ChangeKey> _keys = [];
    private readonly List<ChangeColumn> _columns = [];
    private readonly List<ChangeOldValue> _oldValues = [];
    private readonly List<ChangeNewValue> _newValues = [];

    public ChangeSet ChangeSet { get; } = changeSet;
    public IReadOnlyList<Change> Changes => _changes;
    public IReadOnlyList<ChangeKey> Keys => _keys;
    public IReadOnlyList<ChangeColumn> Columns => _columns;
    public IReadOnlyList<ChangeOldValue> OldValues => _oldValues;
    public IReadOnlyList<ChangeNewValue> NewValues => _newValues;

    /// <summary>Every entity, in insert order: the change set first, then each change and its rows.</summary>
    public IEnumerable<object> Entities =>
        new object[] { ChangeSet }.Concat(_changes).Concat(_keys).Concat(_columns).Concat(_oldValues).Concat(_newValues);

    /// <summary>Records one changed row. A null old or new value is recorded as an absent row.</summary>
    public void Add(
        string tableName,
        string operation,
        IEnumerable<(string Column, string Value)> keys,
        IEnumerable<(string Column, string? Old, string? New)> columns)
    {
        var seq = _changes.Count + 1;
        var id = ChangeSet.Id;
        _changes.Add(new Change { ChangeSetId = id, Seq = seq, TableName = tableName, Operation = operation });

        foreach (var (column, value) in keys)
            _keys.Add(new ChangeKey { ChangeSetId = id, Seq = seq, KeyColumn = column, KeyValue = value });

        foreach (var (column, oldValue, newValue) in columns)
        {
            _columns.Add(new ChangeColumn { ChangeSetId = id, Seq = seq, Column = column });
            if (oldValue is not null)
                _oldValues.Add(new ChangeOldValue { ChangeSetId = id, Seq = seq, Column = column, OldValue = oldValue });
            if (newValue is not null)
                _newValues.Add(new ChangeNewValue { ChangeSetId = id, Seq = seq, Column = column, NewValue = newValue });
        }
    }
}
