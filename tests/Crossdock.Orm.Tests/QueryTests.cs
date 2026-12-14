using Crossdock.Orm;

namespace Crossdock.Orm.Tests;

public sealed class QueryTests
{
    private const string Text = "FROM item |> WHERE brand = $1 |> SELECT id, name, price, listed";

    private static MemBatchBuilder Items(params (long Id, string Name, decimal? Price)[] rows)
    {
        var b = new MemBatchBuilder(
            ("id", new ColumnKind(OrmKind.Int64)),
            ("name", new ColumnKind(OrmKind.Text)),
            ("price", new ColumnKind(OrmKind.Decimal, 12, 2)),
            ("listed", new ColumnKind(OrmKind.Date)));
        foreach (var (id, name, price) in rows)
        {
            b.Row(id, name, price is { } p ? Decimal128.FromDecimal(p, 2) : null, new DateOnly(2026, 1, 1));
        }
        return b;
    }

    [Fact]
    public async Task Rows_come_back_batch_by_batch_and_the_parameters_are_recorded()
    {
        var exec = new MemExecutor().Answer(Text, Items((1, "bolt", 0.25m), (2, "nut", null)), Items((3, "washer", 1m)));
        var p = OrmParam.Rent(1);
        p[0] = OrmParam.Text("acme");
        using var rows = await Query.RowsAsync<ItemView>(exec, Text, p, 1, default);
        Assert.Equal(2, rows.BatchCount);
        Assert.Equal(3, rows.RowCount);
        var names = new List<string>();
        var prices = new List<decimal?>();
        foreach (var batch in rows)
        {
            foreach (var row in batch)
            {
                names.Add(row.NameString());
                prices.Add(row.Price?.ToDecimal());
            }
        }
        Assert.Equal(["bolt", "nut", "washer"], names);
        Assert.Equal([0.25m, null, 1m], prices);
        Assert.Equal(1, rows[0][1].Id is 2 ? 1 : 0);
        var call = Assert.Single(exec.Calls);
        Assert.Equal(Text, call.Text);
        Assert.Equal([OrmParam.Text("acme")], call.Parameters);
    }

    [Fact]
    public async Task Disposing_the_rows_releases_every_batch()
    {
        var exec = new MemExecutor().Answer(Text, Items((1, "bolt", 1m)));
        var rows = await Query.RowsAsync<ItemView>(exec, Text, OrmParam.Rent(0), 0, default);
        rows.Dispose();
        Assert.Throws<ObjectDisposedException>(() => rows[0][0].Id);
    }

    [Fact]
    public async Task A_batch_of_the_wrong_shape_is_refused_and_released()
    {
        var wrong = new MemBatchBuilder(("id", new ColumnKind(OrmKind.Int32))).Row(1);
        var exec = new MemExecutor().Answer(Text, wrong);
        await Assert.ThrowsAsync<OrmShapeException>(async () =>
            await Query.RowsAsync<ItemView>(exec, Text, OrmParam.Rent(0), 0, default));
    }

    [Fact]
    public async Task Entity_queries_materialize_loaded_entities()
    {
        var exec = new MemExecutor().Answer(Text, Items((1, "bolt", 1m)), Items((2, "nut", 2m)));
        var items = await Query.EntitiesAsync<ItemView, Item>(exec, Text, OrmParam.Rent(0), 0, default);
        Assert.Equal([1L, 2L], items.Select(i => i.Id));
        Assert.All(items, i => Assert.Equal(EntityState.Loaded, i.State));
        Assert.All(items, i => Assert.False(i.IsChanged));
    }

    [Fact]
    public async Task Changes_return_the_rows_affected()
    {
        var exec = new MemExecutor().AnswerChange("FROM item |> WHERE id = $1 |> DELETE", 1);
        var p = OrmParam.Rent(1);
        p[0] = OrmParam.Int64(9);
        Assert.Equal(1, await Query.ChangeAsync(exec, "FROM item |> WHERE id = $1 |> DELETE", p, 1, default));
        Assert.Equal(9L, exec.Calls[0].Parameters[0].Value);
    }

    [Fact]
    public async Task An_unknown_text_throws()
    {
        var exec = new MemExecutor();
        await Assert.ThrowsAsync<InvalidOperationException>(async () =>
            await Query.ChangeAsync(exec, "FROM item |> DELETE", OrmParam.Rent(0), 0, default));
    }

    [Fact]
    public async Task A_cancelled_token_cancels()
    {
        var exec = new MemExecutor().Answer(Text, Items());
        await Assert.ThrowsAsync<OperationCanceledException>(async () =>
            await Query.RowsAsync<ItemView>(exec, Text, OrmParam.Rent(0), 0, new CancellationToken(true)));
    }
}
