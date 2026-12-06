using System.Text;

namespace Crossdock.TermRecord.Terminal;

/// <summary>What the parser found in the output stream.</summary>
internal interface IAnsiHandler
{
    /// <summary>A printable character.</summary>
    void Print(Rune rune);

    /// <summary>A C0 control character: LF, CR, BS, TAB, BEL and the rest.</summary>
    void Execute(char control);

    /// <summary>
    /// A control sequence (ESC [ ... final). <paramref name="parameters"/> holds each numeric parameter, -1 where one was
    /// left empty; <paramref name="privateMarker"/> is '?', '&gt;', '=' or '&lt;' when the sequence starts with one, else '\0'.
    /// </summary>
    void Csi(char privateMarker, IReadOnlyList<int> parameters, string intermediates, char final);

    /// <summary>An escape sequence that is not a control sequence (ESC 7, ESC 8, ESC c, ESC ( B ...).</summary>
    void Escape(string intermediates, char final);

    /// <summary>An operating system command (ESC ] ... BEL or ST), such as a window title.</summary>
    void OperatingSystemCommand(string text);
}

/// <summary>
/// A streaming parser for the ANSI / ECMA-48 escape sequences a terminal understands, after the DEC VT500 state machine
/// (vt100.net/emu/dec_ansi_parser). Output may arrive in chunks that split a sequence or a surrogate pair anywhere; the
/// parser keeps its state between <see cref="Feed"/> calls.
/// </summary>
internal sealed class AnsiParser(IAnsiHandler handler)
{
    private const int MaxParameters = 32;
    private const int MaxOscLength = 4096;

    private enum State
    {
        Ground,
        Escape,
        EscapeIntermediate,
        CsiEntry,
        CsiParam,
        CsiIntermediate,
        CsiIgnore,
        Osc,
        OscEscape,
        StringIgnore,
        StringIgnoreEscape,
    }

    private readonly List<int> _parameters = [];
    private readonly StringBuilder _intermediates = new();
    private readonly StringBuilder _osc = new();
    private State _state = State.Ground;
    private char _privateMarker;
    private int _current = -1;
    private char _highSurrogate;

    public void Feed(ReadOnlySpan<char> text)
    {
        foreach (var c in text)
            Feed(c);
    }

    private void Feed(char c)
    {
        // CAN and SUB abort any sequence; ESC starts a new one from any state except inside a string.
        if (c is '\x18' or '\x1A')
        {
            _state = State.Ground;
            return;
        }

        switch (_state)
        {
            case State.Ground:
                Ground(c);
                break;
            case State.Escape:
                EscapeState(c);
                break;
            case State.EscapeIntermediate:
                if (c == '\x1B')
                    BeginEscape();
                else if (c is >= ' ' and <= '/')
                    _intermediates.Append(c);
                else if (c is >= '0' and <= '~')
                {
                    handler.Escape(_intermediates.ToString(), c);
                    _state = State.Ground;
                }
                else if (c < ' ')
                    handler.Execute(c);
                break;
            case State.CsiEntry:
            case State.CsiParam:
                CsiParam(c);
                break;
            case State.CsiIntermediate:
                if (c == '\x1B')
                    BeginEscape();
                else if (c is >= ' ' and <= '/')
                    _intermediates.Append(c);
                else if (c is >= '@' and <= '~')
                    DispatchCsi(c);
                else if (c < ' ')
                    handler.Execute(c);
                else
                    _state = State.CsiIgnore;
                break;
            case State.CsiIgnore:
                if (c == '\x1B')
                    BeginEscape();
                else if (c is >= '@' and <= '~')
                    _state = State.Ground;
                else if (c < ' ')
                    handler.Execute(c);
                break;
            case State.Osc:
                if (c == '\x07')
                    EndOsc();
                else if (c == '\x1B')
                    _state = State.OscEscape;
                else if (c >= ' ' && _osc.Length < MaxOscLength)
                    _osc.Append(c);
                break;
            case State.OscEscape:
                if (c == '\\')
                    EndOsc();
                else
                {
                    EndOsc();
                    BeginEscape();
                    EscapeState(c);
                }

                break;
            case State.StringIgnore:
                if (c == '\x1B')
                    _state = State.StringIgnoreEscape;
                else if (c == '\x07')
                    _state = State.Ground;
                break;
            case State.StringIgnoreEscape:
                _state = c == '\\' ? State.Ground : State.StringIgnore;
                break;
        }
    }

    private void Ground(char c)
    {
        if (c == '\x1B')
        {
            BeginEscape();
            return;
        }

        if (c < ' ' || c == '\x7F')
        {
            if (c != '\x7F')
                handler.Execute(c);
            return;
        }

        if (char.IsHighSurrogate(c))
        {
            _highSurrogate = c;
            return;
        }

        if (char.IsLowSurrogate(c))
        {
            if (_highSurrogate != '\0')
                handler.Print(new Rune(_highSurrogate, c));
            else
                handler.Print(Rune.ReplacementChar);
            _highSurrogate = '\0';
            return;
        }

        if (_highSurrogate != '\0')
        {
            handler.Print(Rune.ReplacementChar); // an unpaired high surrogate
            _highSurrogate = '\0';
        }

        // C1 controls (U+0080 to U+009F) are not printed.
        if (c is >= '\x80' and <= '\x9F')
            return;
        handler.Print(new Rune(c));
    }

    private void BeginEscape()
    {
        _state = State.Escape;
        _intermediates.Clear();
    }

    private void EscapeState(char c)
    {
        switch (c)
        {
            case '\x1B':
                BeginEscape();
                break;
            case '[':
                _state = State.CsiEntry;
                _parameters.Clear();
                _intermediates.Clear();
                _privateMarker = '\0';
                _current = -1;
                break;
            case ']':
                _state = State.Osc;
                _osc.Clear();
                break;
            case 'P' or 'X' or '^' or '_': // DCS, SOS, PM, APC: strings the screen does not use
                _state = State.StringIgnore;
                break;
            case >= ' ' and <= '/':
                _intermediates.Append(c);
                _state = State.EscapeIntermediate;
                break;
            case >= '0' and <= '~':
                handler.Escape("", c);
                _state = State.Ground;
                break;
            default:
                if (c < ' ')
                    handler.Execute(c);
                break;
        }
    }

    private void CsiParam(char c)
    {
        if (c == '\x1B')
        {
            BeginEscape();
            return;
        }

        if (c < ' ')
        {
            handler.Execute(c);
            return;
        }

        if (c is >= '0' and <= '9')
        {
            _state = State.CsiParam;
            _current = _current < 0 ? c - '0' : Math.Min(_current * 10 + (c - '0'), 99_999);
            return;
        }

        if (c is ';' or ':')
        {
            _state = State.CsiParam;
            AddParameter();
            return;
        }

        if (c is '?' or '>' or '=' or '<')
        {
            if (_state == State.CsiEntry)
            {
                _privateMarker = c;
                _state = State.CsiParam;
            }
            else
                _state = State.CsiIgnore;
            return;
        }

        if (c is >= ' ' and <= '/')
        {
            _intermediates.Append(c);
            _state = State.CsiIntermediate;
            return;
        }

        if (c is >= '@' and <= '~')
        {
            DispatchCsi(c);
            return;
        }

        _state = State.CsiIgnore;
    }

    private void AddParameter()
    {
        if (_parameters.Count < MaxParameters)
            _parameters.Add(_current);
        _current = -1;
    }

    private void DispatchCsi(char final)
    {
        if (_current >= 0 || _parameters.Count > 0)
            AddParameter();
        handler.Csi(_privateMarker, _parameters.ToArray(), _intermediates.ToString(), final);
        _state = State.Ground;
    }

    private void EndOsc()
    {
        handler.OperatingSystemCommand(_osc.ToString());
        _osc.Clear();
        _state = State.Ground;
    }
}
