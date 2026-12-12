namespace Crossdock.CrossDb.Native.Tests;

/// <summary>
/// The generated C# structs have the sizes and field offsets <c>crossdb.abi</c> declares, in the running .NET (wiki
/// CrossDB-C-ABI, "ABI declaration file"). Needs no library.
/// </summary>
public sealed class LayoutTests
{
    [Fact]
    public void Every_struct_size_and_field_offset_matches_its_declaration()
    {
        var rows = CrossDbNative.Layout();
        Assert.NotEmpty(rows);
        var wrong = rows.Where(r => r.Actual != r.Declared).Select(r => $"{r.Name}: {r.Actual} != {r.Declared}");
        Assert.Empty(wrong);
    }

    [Fact]
    public void Every_struct_of_the_declaration_file_is_checked()
    {
        var structs = CrossDbNative.Layout().Select(r => r.Name).Where(n => !n.Contains('.')).ToArray();
        Assert.Equal(12, structs.Length);
    }
}
