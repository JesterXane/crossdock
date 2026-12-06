using System.Globalization;
using System.Text;

namespace Crossdock.TermRecord.Terminal;

internal enum ColorKind : byte
{
    Default,
    Indexed,
    Rgb,
}

/// <summary>A terminal color: the default, one of the 256 indexed colors, or 24-bit RGB.</summary>
internal readonly record struct TerminalColor(ColorKind Kind, byte Index, byte R, byte G, byte B)
{
    public static TerminalColor Default => default;

    public static TerminalColor Indexed(int index) => new(ColorKind.Indexed, (byte)index, 0, 0, 0);

    public static TerminalColor Rgb(int r, int g, int b) => new(ColorKind.Rgb, 0, (byte)r, (byte)g, (byte)b);
}

[Flags]
internal enum TextAttributes : byte
{
    None = 0,
    Bold = 1,
    Dim = 2,
    Italic = 4,
    Underline = 8,
    Inverse = 16,
    Strikethrough = 32,
}

/// <summary>How a cell is drawn: foreground, background and attributes.</summary>
internal readonly record struct CellStyle(TerminalColor Foreground, TerminalColor Background, TextAttributes Attributes)
{
    public static CellStyle Plain => default;
}

/// <summary>A run of characters with one style on one line.</summary>
internal sealed record StyledRun(string Text, CellStyle Style);

/// <summary>One screen line as runs of the same style. Two lines with the same runs are equal.</summary>
internal sealed class ScreenLine(IReadOnlyList<StyledRun> runs) : IEquatable<ScreenLine>
{
    private string? _key;

    public IReadOnlyList<StyledRun> Runs { get; } = runs;

    /// <summary>The text without styles.</summary>
    public string Text => string.Concat(Runs.Select(r => r.Text));

    /// <summary>A value that identifies the line's content and styles.</summary>
    public string Key => _key ??= string.Join('\u0001', Runs.Select(r => $"{r.Style}\u0002{r.Text}"));

    public bool Equals(ScreenLine? other) => other is not null && Key == other.Key;

    public override bool Equals(object? obj) => Equals(obj as ScreenLine);

    public override int GetHashCode() => Key.GetHashCode(StringComparison.Ordinal);
}

/// <summary>The screen at one moment: its lines and the cursor.</summary>
internal sealed record ScreenSnapshot(int Columns, IReadOnlyList<ScreenLine> Lines, int CursorRow, int CursorColumn, bool CursorVisible)
{
    public bool SameContent(ScreenSnapshot other) =>
        Lines.Count == other.Lines.Count
        && Lines.Zip(other.Lines).All(p => p.First.Equals(p.Second))
        && CursorRow == other.CursorRow && CursorColumn == other.CursorColumn && CursorVisible == other.CursorVisible;

    /// <summary>The text of every line, without trailing spaces.</summary>
    public string PlainText => string.Join('\n', Lines.Select(l => l.Text.TrimEnd()));
}

/// <summary>
/// A terminal screen of fixed size, driven by <see cref="AnsiParser"/>: the cell grid, the cursor, the current style and
/// scrolling. It understands what command-line programs print: text, CR, LF, BS, TAB, SGR colors and attributes (16, 256
/// and 24-bit colors), cursor movement, erasing, inserting and deleting characters and lines, scrolling and cursor
/// visibility. Other sequences (titles, modes, queries) are parsed and ignored.
/// </summary>
/// <remarks>
/// Recorded output comes through a pipe, not a terminal, so no line discipline turns LF into CR LF; the screen does it
/// (as a terminal's "onlcr" setting would). Every character takes one cell.
/// </remarks>
internal sealed class Screen : IAnsiHandler
{
    private readonly Cell[][] _cells;
    private readonly AnsiParser _parser;
    private CellStyle _style;
    private int _row;
    private int _column;
    private bool _pendingWrap;
    private bool _cursorVisible = true;
    private (int Row, int Column, CellStyle Style) _saved;

    private readonly record struct Cell(Rune Rune, CellStyle Style)
    {
        public static Cell Blank(CellStyle style) => new(new Rune(' '), style with { Attributes = TextAttributes.None, Foreground = TerminalColor.Default });
    }

    public Screen(int columns, int rows)
    {
        ArgumentOutOfRangeException.ThrowIfLessThan(columns, 1);
        ArgumentOutOfRangeException.ThrowIfLessThan(rows, 1);
        Columns = columns;
        Rows = rows;
        _cells = new Cell[rows][];
        for (var r = 0; r < rows; r++)
            _cells[r] = BlankLine(CellStyle.Plain);
        _parser = new AnsiParser(this);
    }

    public int Columns { get; }

    public int Rows { get; }

    /// <summary>
    /// Where the screen sends its answers to the queries a program may write (a live terminal answers them on the program's
    /// input): device status (CSI 5 n), the cursor position (CSI 6 n) and primary device attributes (CSI c). Null when
    /// nothing listens, as when a recording is replayed.
    /// </summary>
    public Action<string>? Reply { get; set; }

    public int CursorRow => _row;

    public int CursorColumn => _column;

    /// <summary>Lines scrolled off the top since the screen was created.</summary>
    public int ScrolledLines { get; private set; }

    public void Write(ReadOnlySpan<char> text) => _parser.Feed(text);

    public ScreenSnapshot Snapshot()
    {
        var lines = new ScreenLine[Rows];
        for (var r = 0; r < Rows; r++)
            lines[r] = ToLine(_cells[r]);
        return new ScreenSnapshot(Columns, lines, _row, _column, _cursorVisible);
    }

    private static ScreenLine ToLine(Cell[] cells)
    {
        var runs = new List<StyledRun>();
        var text = new StringBuilder();
        var style = cells[0].Style;
        foreach (var cell in cells)
        {
            if (cell.Style != style)
            {
                runs.Add(new StyledRun(text.ToString(), style));
                text.Clear();
                style = cell.Style;
            }

            text.Append(cell.Rune.ToString());
        }

        runs.Add(new StyledRun(text.ToString(), style));
        return new ScreenLine(runs);
    }

    // ---- IAnsiHandler ----

    public void Print(Rune rune)
    {
        if (_pendingWrap)
        {
            _column = 0;
            LineFeed();
            _pendingWrap = false;
        }

        _cells[_row][_column] = new Cell(rune, _style);
        if (_column == Columns - 1)
            _pendingWrap = true;
        else
            _column++;
    }

    public void Execute(char control)
    {
        switch (control)
        {
            case '\n' or '\v' or '\f':
                _column = 0; // onlcr: LF is CR LF
                LineFeed();
                break;
            case '\r':
                _column = 0;
                _pendingWrap = false;
                break;
            case '\b':
                _column = Math.Max(0, _column - 1);
                _pendingWrap = false;
                break;
            case '\t':
                _column = Math.Min(Columns - 1, (_column / 8 + 1) * 8);
                _pendingWrap = false;
                break;
        }
    }

    public void Csi(char privateMarker, IReadOnlyList<int> parameters, string intermediates, char final)
    {
        if (intermediates.Length > 0)
            return;

        if (privateMarker == '?')
        {
            if (final is 'h' or 'l' && parameters.Contains(25))
                _cursorVisible = final == 'h';
            return;
        }

        if (privateMarker != '\0')
            return;

        int P(int index, int fallback) => index < parameters.Count && parameters[index] > 0 ? parameters[index] : fallback;

        switch (final)
        {
            case 'n' when P(0, 0) == 5:
                Reply?.Invoke("\e[0n");
                break;
            case 'n' when P(0, 0) == 6:
                Reply?.Invoke(string.Create(CultureInfo.InvariantCulture, $"\e[{_row + 1};{_column + 1}R"));
                break;
            case 'c' when P(0, 0) == 0:
                Reply?.Invoke("\e[?1;2c");
                break;
            case 'm':
                SelectGraphicRendition(parameters);
                break;
            case 'A':
                MoveTo(_row - P(0, 1), _column);
                break;
            case 'B' or 'e':
                MoveTo(_row + P(0, 1), _column);
                break;
            case 'C' or 'a':
                MoveTo(_row, _column + P(0, 1));
                break;
            case 'D':
                MoveTo(_row, _column - P(0, 1));
                break;
            case 'E':
                MoveTo(_row + P(0, 1), 0);
                break;
            case 'F':
                MoveTo(_row - P(0, 1), 0);
                break;
            case 'G' or '`':
                MoveTo(_row, P(0, 1) - 1);
                break;
            case 'd':
                MoveTo(P(0, 1) - 1, _column);
                break;
            case 'H' or 'f':
                MoveTo(P(0, 1) - 1, P(1, 1) - 1);
                break;
            case 'J':
                EraseInDisplay(parameters.Count > 0 ? Math.Max(parameters[0], 0) : 0);
                break;
            case 'K':
                EraseInLine(parameters.Count > 0 ? Math.Max(parameters[0], 0) : 0);
                break;
            case 'X':
                Fill(_row, _column, Math.Min(Columns, _column + P(0, 1)));
                break;
            case 'P':
                DeleteCharacters(P(0, 1));
                break;
            case '@':
                InsertCharacters(P(0, 1));
                break;
            case 'L':
                InsertLines(P(0, 1));
                break;
            case 'M':
                DeleteLines(P(0, 1));
                break;
            case 'S':
                for (var i = 0; i < P(0, 1); i++)
                    ScrollUp();
                break;
            case 'T':
                for (var i = 0; i < Math.Min(P(0, 1), Rows); i++)
                    InsertLinesAt(0, 1);
                break;
            case 's':
                Save();
                break;
            case 'u':
                Restore();
                break;
        }
    }

    public void Escape(string intermediates, char final)
    {
        if (intermediates.Length > 0)
            return; // character set designations and the like
        switch (final)
        {
            case '7':
                Save();
                break;
            case '8':
                Restore();
                break;
            case 'D':
                LineFeed();
                break;
            case 'E':
                _column = 0;
                LineFeed();
                break;
            case 'M':
                if (_row == 0)
                    InsertLinesAt(0, 1);
                else
                    _row--;
                break;
            case 'c':
                for (var r = 0; r < Rows; r++)
                    _cells[r] = BlankLine(CellStyle.Plain);
                _style = CellStyle.Plain;
                MoveTo(0, 0);
                _cursorVisible = true;
                break;
        }
    }

    public void OperatingSystemCommand(string text)
    {
        // Window titles and hyperlinks are not drawn.
    }

    // ---- Operations ----

    private void LineFeed()
    {
        _pendingWrap = false;
        if (_row == Rows - 1)
            ScrollUp();
        else
            _row++;
    }

    private void ScrollUp()
    {
        for (var r = 0; r < Rows - 1; r++)
            _cells[r] = _cells[r + 1];
        _cells[Rows - 1] = BlankLine(_style);
        ScrolledLines++;
    }

    private void MoveTo(int row, int column)
    {
        _row = Math.Clamp(row, 0, Rows - 1);
        _column = Math.Clamp(column, 0, Columns - 1);
        _pendingWrap = false;
    }

    private void Save() => _saved = (_row, _column, _style);

    private void Restore()
    {
        MoveTo(_saved.Row, _saved.Column);
        _style = _saved.Style;
    }

    private void EraseInDisplay(int mode)
    {
        switch (mode)
        {
            case 0:
                Fill(_row, _column, Columns);
                for (var r = _row + 1; r < Rows; r++)
                    _cells[r] = BlankLine(_style);
                break;
            case 1:
                for (var r = 0; r < _row; r++)
                    _cells[r] = BlankLine(_style);
                Fill(_row, 0, _column + 1);
                break;
            default:
                for (var r = 0; r < Rows; r++)
                    _cells[r] = BlankLine(_style);
                break;
        }
    }

    private void EraseInLine(int mode)
    {
        switch (mode)
        {
            case 0:
                Fill(_row, _column, Columns);
                break;
            case 1:
                Fill(_row, 0, _column + 1);
                break;
            default:
                Fill(_row, 0, Columns);
                break;
        }
    }

    private void Fill(int row, int from, int to)
    {
        for (var c = from; c < to; c++)
            _cells[row][c] = Cell.Blank(_style);
    }

    private void DeleteCharacters(int count)
    {
        var line = _cells[_row];
        count = Math.Min(count, Columns - _column);
        Array.Copy(line, _column + count, line, _column, Columns - _column - count);
        Fill(_row, Columns - count, Columns);
    }

    private void InsertCharacters(int count)
    {
        var line = _cells[_row];
        count = Math.Min(count, Columns - _column);
        Array.Copy(line, _column, line, _column + count, Columns - _column - count);
        Fill(_row, _column, _column + count);
    }

    private void InsertLines(int count) => InsertLinesAt(_row, count);

    private void InsertLinesAt(int row, int count)
    {
        count = Math.Min(count, Rows - row);
        for (var r = Rows - 1; r >= row + count; r--)
            _cells[r] = _cells[r - count];
        for (var r = row; r < row + count; r++)
            _cells[r] = BlankLine(_style);
    }

    private void DeleteLines(int count)
    {
        count = Math.Min(count, Rows - _row);
        for (var r = _row; r < Rows - count; r++)
            _cells[r] = _cells[r + count];
        for (var r = Rows - count; r < Rows; r++)
            _cells[r] = BlankLine(_style);
    }

    private Cell[] BlankLine(CellStyle style)
    {
        var line = new Cell[Columns];
        Array.Fill(line, Cell.Blank(style));
        return line;
    }

    private void SelectGraphicRendition(IReadOnlyList<int> parameters)
    {
        if (parameters.Count == 0)
        {
            _style = CellStyle.Plain;
            return;
        }

        for (var i = 0; i < parameters.Count; i++)
        {
            var p = Math.Max(parameters[i], 0);
            switch (p)
            {
                case 0:
                    _style = CellStyle.Plain;
                    break;
                case 1:
                    _style = _style with { Attributes = _style.Attributes | TextAttributes.Bold };
                    break;
                case 2:
                    _style = _style with { Attributes = _style.Attributes | TextAttributes.Dim };
                    break;
                case 3:
                    _style = _style with { Attributes = _style.Attributes | TextAttributes.Italic };
                    break;
                case 4:
                    _style = _style with { Attributes = _style.Attributes | TextAttributes.Underline };
                    break;
                case 7:
                    _style = _style with { Attributes = _style.Attributes | TextAttributes.Inverse };
                    break;
                case 9:
                    _style = _style with { Attributes = _style.Attributes | TextAttributes.Strikethrough };
                    break;
                case 21 or 22:
                    _style = _style with { Attributes = _style.Attributes & ~(TextAttributes.Bold | TextAttributes.Dim) };
                    break;
                case 23:
                    _style = _style with { Attributes = _style.Attributes & ~TextAttributes.Italic };
                    break;
                case 24:
                    _style = _style with { Attributes = _style.Attributes & ~TextAttributes.Underline };
                    break;
                case 27:
                    _style = _style with { Attributes = _style.Attributes & ~TextAttributes.Inverse };
                    break;
                case 29:
                    _style = _style with { Attributes = _style.Attributes & ~TextAttributes.Strikethrough };
                    break;
                case >= 30 and <= 37:
                    _style = _style with { Foreground = TerminalColor.Indexed(p - 30) };
                    break;
                case 38:
                    _style = _style with { Foreground = ExtendedColor(parameters, ref i) };
                    break;
                case 39:
                    _style = _style with { Foreground = TerminalColor.Default };
                    break;
                case >= 40 and <= 47:
                    _style = _style with { Background = TerminalColor.Indexed(p - 40) };
                    break;
                case 48:
                    _style = _style with { Background = ExtendedColor(parameters, ref i) };
                    break;
                case 49:
                    _style = _style with { Background = TerminalColor.Default };
                    break;
                case >= 90 and <= 97:
                    _style = _style with { Foreground = TerminalColor.Indexed(p - 90 + 8) };
                    break;
                case >= 100 and <= 107:
                    _style = _style with { Background = TerminalColor.Indexed(p - 100 + 8) };
                    break;
            }
        }
    }

    /// <summary>38;5;n (256 colors) or 38;2;r;g;b (24-bit); <paramref name="i"/> moves past the parameters used.</summary>
    private static TerminalColor ExtendedColor(IReadOnlyList<int> parameters, ref int i)
    {
        int At(int index) => index < parameters.Count ? Math.Clamp(parameters[index], 0, 255) : 0;

        if (i + 1 < parameters.Count && parameters[i + 1] == 5)
        {
            var color = TerminalColor.Indexed(At(i + 2));
            i += 2;
            return color;
        }

        if (i + 1 < parameters.Count && parameters[i + 1] == 2)
        {
            var color = TerminalColor.Rgb(At(i + 2), At(i + 3), At(i + 4));
            i += 4;
            return color;
        }

        return TerminalColor.Default;
    }
}
