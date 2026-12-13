using Crossdock.Orm;

namespace Crossdock.Orm.Tests;

// A hand-written view and entity in the shape ORM-CSharp-Output gives generated code, so the runtime is tested
// without the generator.

public readonly ref struct ItemView : IEntityRow<ItemView, Item>
{
    private static readonly ColumnKind[] Kinds =
    [
        new(OrmKind.Int64),
        new(OrmKind.Text),
        new(OrmKind.Decimal, 12, 2),
        new(OrmKind.Date),
    ];

    private readonly BatchReader _batch;
    private readonly int _row;

    private ItemView(BatchReader batch, int row)
    {
        _batch = batch;
        _row = row;
    }

    public static ReadOnlySpan<ColumnKind> Columns => Kinds;

    public static ItemView Create(BatchReader batch, int row) => new(batch, row);

    public static Item ToEntity(ItemView row) => Item.FromView(row);

    public long Id => _batch.Int64(0, _row);

    public ReadOnlySpan<byte> Name => _batch.Bytes(1, _row);

    public string NameString() => _batch.String(1, _row);

    public Decimal128? Price => _batch.IsNull(2, _row) ? null : _batch.Decimal(2, _row, 2);

    public DateOnly Listed => _batch.Date(3, _row);
}

public sealed class Item
{
    private string _name;
    private ulong _dirty0;
    private Original<string> _originalName;

    public Item(long id, string name)
    {
        Id = id;
        _name = name;
        State = EntityState.New;
    }

    public static Item FromView(ItemView row) => new(row.Id, row.NameString()) { State = EntityState.Loaded };

    public long Id { get; }

    public EntityState State { get; private set; }

    public string Name
    {
        get => _name;
        set
        {
            if (State == EntityState.Loaded)
            {
                Track.Change(ref _dirty0, 0, ref _originalName, _name, value);
            }
            _name = value;
        }
    }

    public bool IsChanged => _dirty0 != 0;

    public Original<string> OriginalName => _originalName;

    public List<int> Changed()
    {
        var list = new List<int>();
        Track.Bits(_dirty0, 1, list);
        return list;
    }
}
