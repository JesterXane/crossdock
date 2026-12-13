using System.Reflection;
using Crossdock.Orm;
using Crossdock.Orm.Generated.Tests.Orm;

namespace Crossdock.Orm.Generated.Tests;

/// <summary>Where the build put things, from the project file's <c>AssemblyMetadata</c>.</summary>
internal static class Paths
{
    public static string Get(string key) =>
        typeof(Paths).Assembly.GetCustomAttributes<AssemblyMetadataAttribute>().Single(a => a.Key == key).Value!;

    public static string OrmOut => Get("OrmOut");

    public static string RepoRoot => Get("RepoRoot");
}

// The code the MSBuild target generated into this project (JAM-963 decision 27). Its build needs Rust.
[Trait("Toolchain", "Rust")]
public sealed class GeneratedTests
{
    [Fact]
    public void The_target_writes_what_the_generator_snapshot_holds()
    {
        var generated = File.ReadAllText(Path.Combine(Paths.OrmOut, "types.g.cs"));
        var snapshot = File.ReadAllText(Path.Combine(Paths.RepoRoot, "orm", "crates", "orm-codegen", "snapshots", "types.cs"));
        // The same file but for the namespace: the item's Namespace metadata here, decision 33's in the snapshot.
        Assert.Equal(
            snapshot.Replace("Crossdock.Orm.Snapshots.Types", "Crossdock.Orm.Generated.Tests.Kinds"),
            generated);
    }

    [Fact]
    public void The_default_namespace_is_the_root_namespace_dot_Orm()
    {
        Assert.Equal("Crossdock.Orm.Generated.Tests.Orm", typeof(Holder).Namespace);
        Assert.Equal("Crossdock.Orm.Generated.Tests.Kinds", typeof(Kinds.Sample).Namespace);
    }

    [Fact]
    public void The_stamp_holds_the_schema_hash_the_namespace_and_the_compiler_hash()
    {
        var stamp = File.ReadAllText(Path.Combine(Paths.OrmOut, "nulls.cxs.stamp")).Trim().Split(' ');
        Assert.Equal(3, stamp.Length);
        Assert.Matches("^[0-9A-F]{64}$", stamp[0]);
        Assert.Equal("Crossdock.Orm.Generated.Tests.Orm", stamp[1]);
        Assert.Matches("^[0-9A-F]{64}$", stamp[2]);
    }

    private static MemBatchBuilder Holders()
    {
        var b = new MemBatchBuilder([.. HolderView.Columns.ToArray().Select((k, i) => ($"c{i}", k))]);
        b.Row(1L, "first", new byte[] { 1 }, "{}", new byte[] { 2 }, new Hierarchy([3]));
        b.Row(2L, null, null, null, null, null);
        return b;
    }

    [Fact]
    public async Task Nullable_span_columns_show_null_through_IsNull()
    {
        var exec = new MemExecutor().Answer(NullsQueries.HolderByIdText, Holders());
        using var rows = await NullsQueries.HolderByIdViewsAsync(exec, 1);
        var set = rows[0][0];
        Assert.False(set.LabelIsNull || set.PayloadIsNull || set.BodyIsNull || set.DocIsNull || set.PlaceIsNull);
        Assert.Equal("first", set.LabelString());
        Assert.Equal(new byte[] { 1 }, set.Payload.ToArray());
        Assert.Equal(new Hierarchy([3]), set.Place);
        Assert.Equal(new byte[] { 0x81, 0x03 }, set.PlaceBytes.ToArray());

        var empty = rows[0][1];
        Assert.True(empty.LabelIsNull && empty.PayloadIsNull && empty.BodyIsNull && empty.DocIsNull && empty.PlaceIsNull);
        Assert.True(empty.Label.IsEmpty && empty.Payload.IsEmpty && empty.Doc.IsEmpty && empty.PlaceBytes.IsEmpty);
        Assert.Null(empty.LabelString());
        Assert.Null(empty.BodyString());
        Assert.Null(empty.Place);
    }

    [Fact]
    public async Task Entities_keep_null_and_track_byte_changes_by_content()
    {
        var exec = new MemExecutor().Answer(NullsQueries.HolderByIdText, Holders());
        var holders = await NullsQueries.HolderByIdAsync(exec, 1);
        Assert.Equal(new byte[] { 1 }, holders[0].Payload);
        Assert.Null(holders[1].Payload);
        Assert.Null(holders[1].Place);

        var h = holders[0];
        h.Payload = [1];
        Assert.False(h.IsChanged(HolderColumn.Payload));
        h.Payload = null;
        Assert.Equal([HolderColumn.Payload], h.Changed());
        Assert.Equal(new byte[] { 1 }, h.OriginalPayload.Value);
        h.Payload = [1];
        Assert.Empty(h.Changed());
    }

    [Fact]
    public async Task A_nullable_parameter_binds_NULL()
    {
        var exec = new MemExecutor().AnswerChange(NullsQueries.SetPayloadText, 1);
        Assert.Equal(1, await NullsQueries.SetPayloadAsync(exec, 7, null));
        var p = Assert.Single(exec.Calls).Parameters;
        Assert.Equal(OrmParam.Int64(7), p[0]);
        Assert.True(p[1].IsNull);
    }
}
