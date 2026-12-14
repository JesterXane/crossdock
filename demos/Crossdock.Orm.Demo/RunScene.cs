using Crossdock.Orm.Demo.Pim;

namespace Crossdock.Orm.Demo;

/// <summary>
/// The run scene: the C# this demo's own build generated from orm-query's golden <c>queries-pipe.cxs</c>, run on the
/// in-memory executor, which answers with batches laid out exactly as DB 27's C ABI lays them out (JAM-963 decision 19).
/// </summary>
internal sealed class RunScene(Narrator n)
{
    private static readonly Guid Brand = Guid.Parse("0190a1b2-0000-7000-8000-000000000001");
    private static readonly Guid Bolt = Guid.Parse("0190a1b2-0000-7000-8000-00000000000a");

    /// <summary>The batch an executor would return for <c>items_by_brand</c>: two items, one discontinued.</summary>
    private static MemBatchBuilder Items() =>
        new MemBatchBuilder(Named(ItemView.Columns))
            .Row(Bolt, "SKU-1", "Bolt", Brand, null)
            .Row(Guid.Parse("0190a1b2-0000-7000-8000-00000000000b"), "SKU-2", "Nut", Brand, new DateOnly(2026, 6, 30));

    private static (string, ColumnKind)[] Named(ReadOnlySpan<ColumnKind> kinds)
    {
        var named = new (string, ColumnKind)[kinds.Length];
        for (var i = 0; i < kinds.Length; i++)
        {
            named[i] = ($"c{i}", kinds[i]);
        }
        return named;
    }

    public bool Run()
    {
        n.Title("Scene: run. The generated C# on the in-memory executor");
        var dirty = Dirty().GetAwaiter().GetResult();
        var views = Views().GetAwaiter().GetResult();
        var calls = Calls().GetAwaiter().GetResult();
        var shape = Shape().GetAwaiter().GetResult();
        var ok = dirty && views && calls && shape;
        if (ok)
        {
            n.Good("Entities tracked their changes, views read in place, and every call was typed.");
        }
        else
        {
            n.Bad("the generated code didn't behave as expected");
        }
        return ok;
    }

    private async Task<bool> Dirty()
    {
        n.Step("Load tracked entities through a generated query method");
        var exec = new MemExecutor().Answer(PimQueries.ItemsByBrandText, Items());
        n.Code("var items = await PimQueries.ItemsByBrandAsync(exec, brand);");
        var items = await PimQueries.ItemsByBrandAsync(exec, Brand);
        var item = items[0];
        n.Data($"-> {items.Count} items; items[0]: {item.State}, Name \"{item.Name}\", Changed() [{string.Join(", ", item.Changed())}]");

        n.Code("item.Name = \"Hex bolt\"; item.DiscontinuedOn = new DateOnly(2026, 11, 30);");
        item.Name = "Hex bolt";
        item.DiscontinuedOn = new DateOnly(2026, 11, 30);
        var changed = item.Changed();
        n.Data($"-> Changed() [{string.Join(", ", changed)}]; OriginalName \"{item.OriginalName.Value}\"; "
            + $"OriginalDiscontinuedOn {(item.OriginalDiscontinuedOn.Value is { } d ? d.ToString("yyyy-MM-dd") : "null")}");

        n.Code("item.Name = \"Bolt\";   // back to the loaded value");
        item.Name = "Bolt";
        var after = item.Changed();
        n.Data($"-> Changed() [{string.Join(", ", after)}]; OriginalName.HasValue {item.OriginalName.HasValue}");
        n.Say("A dirty bit per column, cleared when a value returns to what was loaded: an update writes only what differs.");

        return item.State == EntityState.Loaded
            && changed.SequenceEqual([ItemColumn.Name, ItemColumn.DiscontinuedOn])
            && after.SequenceEqual([ItemColumn.DiscontinuedOn])
            && !item.OriginalName.HasValue;
    }

    private async Task<bool> Views()
    {
        n.Step("Read a view query's rows in place, from two batches");
        var first = new MemBatchBuilder(Named(NamesRow.Columns)).Row("Bolt", "Acme");
        var second = new MemBatchBuilder(Named(NamesRow.Columns))
            .Row("Stainless hex bolt, M8 x 40", "Acme Fasteners International");
        var exec = new MemExecutor().Answer(PimQueries.NamesText, first, second);
        n.Code("using var rows = await PimQueries.NamesAsync(exec, \"SKU-1\", since: null);");
        using var rows = await PimQueries.NamesAsync(exec, "SKU-1", null);
        n.Code("foreach (var batch in rows) foreach (var row in batch) ...");
        var seen = 0;
        var b = 0;
        foreach (var batch in rows)
        {
            b++;
            foreach (var row in batch)
            {
                seen++;
                n.Data($"batch {b}: Name \"{row.NameString()}\" ({row.Name.Length} UTF-8 bytes, a span over the batch), Brand \"{row.BrandString()}\"");
            }
        }
        n.Say("Each batch's layout is checked once against the row type; rows are ref structs over its memory, not copies.");

        n.Step("A NULL through a table view: discontinued_on is nullable");
        var views = new MemExecutor().Answer(PimQueries.ItemsByBrandText, Items());
        n.Code("using var items = await PimQueries.ItemsByBrandViewsAsync(exec, brand);");
        using var itemRows = await PimQueries.ItemsByBrandViewsAsync(views, Brand);
        var nulls = 0;
        foreach (var batch in itemRows)
        {
            foreach (var v in batch)
            {
                n.Data($"{v.SkuString()} -> DiscontinuedOn {(v.DiscontinuedOn is { } d ? d.ToString("yyyy-MM-dd") : "null")}");
                nulls += v.DiscontinuedOn is null ? 1 : 0;
            }
        }
        return seen == 2 && rows.BatchCount == 2 && nulls == 1;
    }

    private async Task<bool> Calls()
    {
        n.Step("Typed calls: each one's run text and parameters, as the executor received them");
        var exec = new MemExecutor()
            .Answer(PimQueries.NamesText)
            .AnswerChange(PimQueries.RenameText, 1);
        n.Code("await PimQueries.NamesAsync(exec, \"SKU-2\", new DateOnly(2026, 1, 1));");
        using (await PimQueries.NamesAsync(exec, "SKU-2", new DateOnly(2026, 1, 1)))
        {
        }
        n.Code("var renamed = await PimQueries.RenameAsync(exec, bolt, \"Hex bolt\");");
        var renamed = await PimQueries.RenameAsync(exec, Bolt, "Hex bolt");
        foreach (var (text, parameters) in exec.Calls)
        {
            n.Data(n.Dim(string.Join(' ', text.Split((char[])['\n', ' '], StringSplitOptions.RemoveEmptyEntries))));
            n.Data($"  params [{string.Join(", ", parameters)}]");
        }
        n.Data($"-> renamed {renamed} row(s)");
        return exec.Calls.Count == 2
            && exec.Calls[0].Parameters[1] == OrmParam.Date(new DateOnly(2026, 1, 1))
            && exec.Calls[1].Parameters[0] == OrmParam.Uuid(Bolt)
            && renamed == 1;
    }

    private async Task<bool> Shape()
    {
        n.Step("A batch of the wrong shape: one TEXT column where items_by_brand reads five");
        var wrong = new MemBatchBuilder(("name", new ColumnKind(OrmKind.Text))).Row("Bolt");
        var exec = new MemExecutor().Answer(PimQueries.ItemsByBrandText, wrong);
        try
        {
            await PimQueries.ItemsByBrandAsync(exec, Brand);
            n.Data(n.Red("accepted"));
            return false;
        }
        catch (OrmShapeException e)
        {
            n.Data($"refused: {e.GetType().Name}: {e.Message}");
            return true;
        }
    }
}
