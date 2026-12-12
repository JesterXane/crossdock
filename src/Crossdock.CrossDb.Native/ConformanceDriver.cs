using System.Text;

using static Crossdock.CrossDb.Native.CrossDbNative;

namespace Crossdock.CrossDb.Native;

/// <summary>
/// The C ABI conformance suite's C# driver (DB 27, JAM-754; wiki CrossDB-C-ABI, "Conformance protocol"). It reads a
/// step script, runs each step through the library's C ABI with the generated <c>LibraryImport</c> declarations, and
/// writes the transcript. It compares nothing: <c>crossdb-abi-conformance</c> (Rust) checks the transcript. It does
/// what <c>crossdb/testing/crossdb-abi-conformance/driver/conformance.c</c> does, step for step.
/// </summary>
internal static unsafe class ConformanceDriver
{
    // DB 23's type codes this driver needs (wiki CrossDB-Storage-Format, "Values and types").
    private const byte TypeInt128 = 0x06;
    private const byte TypeInt256 = 0x07;
    private const byte TypeUint128 = 0x0C;
    private const byte TypeUint256 = 0x0D;
    private const byte TypeDecimal = 0x0E;
    private const byte TypeFloat16 = 0x0F;
    private const byte TypeFloat128 = 0x12;
    private const byte TypeFloat256 = 0x13;
    private const byte TypeEdge = 0x22;

    /// <summary>A protocol or library failure the driver can't report in the transcript.</summary>
    internal sealed class DriverException(string what) : Exception("conformance: " + what);

    /// <summary>Runs one step script from <paramref name="input"/>, writing the transcript to <paramref name="output"/>.</summary>
    public static void Run(TextReader input, TextWriter output)
    {
        if (crossdb_abi_version() >> 16 != CROSSDB_ABI_MAJOR)
        {
            throw new DriverException("the library is another major version");
        }
        var run = new RunState(output);
        try
        {
            string? line;
            while ((line = input.ReadLine()) != null)
            {
                run.Step(line.Split(' '));
            }
            if (run.Db != null)
            {
                throw new DriverException("the script did not close the database");
            }
        }
        finally
        {
            run.Abandon();
        }
    }

    private sealed class RunState(TextWriter output)
    {
        public crossdb_db* Db;
        private readonly List<(string Name, IntPtr Conn)> connections = [];
        private crossdb_conn* conn;
        private crossdb_stmt* stmt;
        private bool queue;
        private bool failed;
        private ulong tag;

        public void Step(string[] f)
        {
            switch (f[0], f.Length)
            {
                case ("open", 2):
                {
                    var path = Unhex(f[1]);
                    var o = new crossdb_open_options
                    {
                        size = (uint)sizeof(crossdb_open_options),
                        abi_major = (ushort)CROSSDB_ABI_MAJOR,
                        abi_minor = (ushort)CROSSDB_ABI_MINOR,
                    };
                    crossdb_db* db;
                    fixed (byte* p = path)
                    {
                        if (crossdb_open(p, (ulong)path.Length, &o, &db) != CROSSDB_OK)
                        {
                            // A failed open still writes a handle; free it.
                            crossdb_close(db);
                            throw new DriverException("crossdb_open failed");
                        }
                    }
                    Db = db;
                    break;
                }
                case ("mode", 2):
                    queue = f[1] == "queue";
                    break;
                case ("case", 3):
                    output.Write("case " + f[1] + "\n");
                    conn = Connection(f[2]);
                    failed = false;
                    stmt = null;
                    break;
                case ("setup", 3):
                {
                    var text = Unhex(f[2]);
                    if (!failed)
                    {
                        crossdb_stmt* s;
                        int st;
                        fixed (byte* p = text)
                        {
                            st = crossdb_prepare(conn, Number(f[1]), p, (ulong)text.Length, &s);
                        }
                        if (st != CROSSDB_OK)
                        {
                            ConnError(st);
                            failed = true;
                        }
                        else
                        {
                            failed = !RunExecute(s, print: false);
                            if (crossdb_finalize(s) != CROSSDB_OK)
                            {
                                throw new DriverException("crossdb_finalize failed");
                            }
                        }
                    }
                    break;
                }
                case ("prepare", 3):
                {
                    var text = Unhex(f[2]);
                    if (!failed)
                    {
                        crossdb_stmt* s;
                        int st;
                        fixed (byte* p = text)
                        {
                            st = crossdb_prepare(conn, Number(f[1]), p, (ulong)text.Length, &s);
                        }
                        if (st != CROSSDB_OK)
                        {
                            ConnError(st);
                            failed = true;
                            stmt = null;
                        }
                        else
                        {
                            stmt = s;
                        }
                    }
                    break;
                }
                case ("bind" or "bindtext", 4):
                {
                    var d = Unhex(f[2]);
                    var b = Unhex(f[3]);
                    if (!failed)
                    {
                        var index = Number(f[1]);
                        int st;
                        fixed (byte* dp = d, bp = b)
                        {
                            if (f[0] == "bindtext")
                            {
                                st = crossdb_bind_text(stmt, index, dp, (ulong)d.Length, bp, (ulong)b.Length);
                            }
                            else
                            {
                                var v = new crossdb_value
                                {
                                    size = (uint)sizeof(crossdb_value),
                                    descriptor = dp,
                                    descriptor_len = (ulong)d.Length,
                                    bytes = bp,
                                    bytes_len = (ulong)b.Length,
                                };
                                st = crossdb_bind(stmt, index, &v);
                            }
                        }
                        if (st != CROSSDB_OK)
                        {
                            ConnError(st);
                            failed = true;
                        }
                    }
                    break;
                }
                case ("run", 1):
                    if (!failed)
                    {
                        if (queue)
                        {
                            RunQueue(++tag);
                        }
                        else
                        {
                            RunExecute(stmt, print: true);
                        }
                    }
                    // On a poisoned connection only crossdb_disconnect frees the statement.
                    if (stmt != null)
                    {
                        var st = crossdb_finalize(stmt);
                        if (st != CROSSDB_OK && st != CROSSDB_POISONED)
                        {
                            throw new DriverException("crossdb_finalize failed");
                        }
                    }
                    stmt = null;
                    output.Write("end\n");
                    break;
                case ("close", 1):
                    foreach (var (_, c) in connections)
                    {
                        if (crossdb_disconnect((crossdb_conn*)c) != CROSSDB_OK)
                        {
                            throw new DriverException("crossdb_disconnect failed");
                        }
                    }
                    connections.Clear();
                    if (crossdb_close(Db) != CROSSDB_OK)
                    {
                        throw new DriverException("crossdb_close failed");
                    }
                    Db = null;
                    break;
                default:
                    throw new DriverException("unknown step");
            }
        }

        /// <summary>After a failure, frees what is still open, so the test process can go on.</summary>
        public void Abandon()
        {
            if (Db == null)
            {
                return;
            }
            foreach (var (_, c) in connections)
            {
                crossdb_disconnect((crossdb_conn*)c);
            }
            crossdb_close(Db);
            Db = null;
        }

        private crossdb_conn* Connection(string name)
        {
            foreach (var (n, c) in connections)
            {
                if (n == name)
                {
                    return (crossdb_conn*)c;
                }
            }
            crossdb_conn* created;
            if (crossdb_connect(Db, &created) != CROSSDB_OK)
            {
                throw new DriverException("crossdb_connect failed");
            }
            connections.Add((name, (IntPtr)created));
            return created;
        }

        /// <summary>Runs a prepared statement on the calling thread; writes its batches or its error.</summary>
        private bool RunExecute(crossdb_stmt* s, bool print)
        {
            var st = crossdb_execute(s, null);
            if (st != CROSSDB_OK)
            {
                ConnError(st);
                return false;
            }
            while (true)
            {
                crossdb_batch* batch;
                st = crossdb_fetch(s, &batch);
                if (st == CROSSDB_DONE)
                {
                    return true;
                }
                if (st != CROSSDB_OK)
                {
                    ConnError(st);
                    return false;
                }
                if (print)
                {
                    PutBatch(batch);
                }
                else if (crossdb_batch_release(batch) != CROSSDB_OK)
                {
                    throw new DriverException("crossdb_batch_release failed");
                }
            }
        }

        /// <summary>Runs the prepared statement through the completion queue.</summary>
        private void RunQueue(ulong t)
        {
            var statements = stackalloc crossdb_stmt*[1];
            statements[0] = stmt;
            var sub = new crossdb_submission
            {
                size = (uint)sizeof(crossdb_submission),
                kind = CROSSDB_SUBMIT_STATEMENT,
                tag = t,
                statements = statements,
                statement_count = 1,
            };
            var st = crossdb_submit(conn, &sub);
            if (st != CROSSDB_OK)
            {
                ConnError(st);
                return;
            }
            if (crossdb_wait(conn, CROSSDB_WAIT_FOREVER) != CROSSDB_OK)
            {
                throw new DriverException("crossdb_wait failed");
            }
            var done = new crossdb_completion { size = (uint)sizeof(crossdb_completion) };
            uint count;
            if (crossdb_poll(conn, &done, 1, &count) != CROSSDB_OK || count != 1)
            {
                throw new DriverException("crossdb_poll gave no completion after crossdb_wait");
            }
            if (done.tag != t)
            {
                throw new DriverException("the completion's tag differs");
            }
            int status;
            if (crossdb_reply_status(done.reply, 0, &status) != CROSSDB_OK)
            {
                throw new DriverException("crossdb_reply_status failed");
            }
            if (status != done.status && status != CROSSDB_OK)
            {
                throw new DriverException("the reply's status differs from the completion's");
            }
            if (status != CROSSDB_OK)
            {
                var e = new crossdb_error_info { size = (uint)sizeof(crossdb_error_info) };
                if (crossdb_reply_error(done.reply, 0, &e) != CROSSDB_OK)
                {
                    throw new DriverException("crossdb_reply_error failed");
                }
                PutError(&e);
            }
            else
            {
                for (uint i = 0; ; i++)
                {
                    crossdb_batch* batch;
                    st = crossdb_reply_batch(done.reply, 0, i, &batch);
                    if (st == CROSSDB_DONE)
                    {
                        break;
                    }
                    if (st != CROSSDB_OK)
                    {
                        throw new DriverException("crossdb_reply_batch failed");
                    }
                    PutBatch(batch);
                }
            }
            if (crossdb_reply_release(done.reply) != CROSSDB_OK)
            {
                throw new DriverException("crossdb_reply_release failed");
            }
        }

        private void ConnError(int status)
        {
            var e = new crossdb_error_info { size = (uint)sizeof(crossdb_error_info) };
            if (crossdb_conn_error(conn, &e) != CROSSDB_OK)
            {
                throw new DriverException("crossdb_conn_error failed");
            }
            if (e.status != status)
            {
                throw new DriverException("the error record's status differs from the call's");
            }
            PutError(&e);
        }

        private void PutError(crossdb_error_info* e)
        {
            var line = new StringBuilder();
            line.Append("error ").Append(e->status).Append(' ');
            line.Append(Encoding.ASCII.GetString(e->sqlstate, 5)).Append(' ');
            line.Append(Encoding.UTF8.GetString(e->code, checked((int)e->code_len))).Append(' ');
            line.Append(e->crossql_code != null && e->crossql_code_len > 0
                ? Encoding.UTF8.GetString(e->crossql_code, checked((int)e->crossql_code_len))
                : "-");
            if (e->span_start_line == 0)
            {
                line.Append(" -");
            }
            else
            {
                line.Append(' ').Append(e->span_start_line).Append(':').Append(e->span_start_column)
                    .Append('-').Append(e->span_end_line).Append(':').Append(e->span_end_column);
            }
            output.Write(line.Append('\n').ToString());
        }

        /// <summary>Writes one batch, reading every value from the batch's own buffers, then releases it.</summary>
        private void PutBatch(crossdb_batch* batch)
        {
            crossdb_batch_header* h;
            if (crossdb_batch_info(batch, &h) != CROSSDB_OK || h == null)
            {
                throw new DriverException("crossdb_batch_info failed");
            }
            if (h->size < sizeof(crossdb_batch_header))
            {
                throw new DriverException("the batch header is smaller than this header's");
            }
            output.Write("batch\n");
            for (uint c = 0; c < h->column_count; c++)
            {
                var col = &h->columns[c];
                var labels = new StringBuilder();
                for (uint l = 0; l < col->label_count; l++)
                {
                    if (l > 0)
                    {
                        labels.Append(',');
                    }
                    labels.Append(Hex(col->labels[l].ptr, col->labels[l].len));
                }
                output.Write(
                    $"column {Hex(col->name, col->name_len)} {col->type_code} {col->layout} "
                    + $"{Hex(col->descriptor, col->descriptor_len)} {Hex(col->graph, col->graph_len)} "
                    + $"{(col->label_count == 0 ? "-" : labels.ToString())}\n");
            }
            for (ulong r = 0; r < h->row_count; r++)
            {
                output.Write("row\n");
                for (uint c = 0; c < h->column_count; c++)
                {
                    var col = &h->columns[c];
                    if (((col->validity[r / 64] >> (int)(r % 64)) & 1) == 0)
                    {
                        output.Write("null\n");
                        continue;
                    }
                    switch (col->layout)
                    {
                        case CROSSDB_LAYOUT_FIXED:
                            output.Write("value " + Hex(col->data + r * col->width, col->width) + "\n");
                            break;
                        case CROSSDB_LAYOUT_VARIABLE:
                        {
                            var start = r == 0 ? 0 : col->offsets[r - 1];
                            output.Write("value " + Hex(col->data + start, col->offsets[r] - start) + "\n");
                            break;
                        }
                        case CROSSDB_LAYOUT_ELEMENT:
                        {
                            var edge = col->type_code == TypeEdge;
                            var table = edge ? h->edges : h->nodes;
                            var count = edge ? h->edge_count : h->node_count;
                            var index = *(uint*)(col->data + r * 4);
                            if (index >= count)
                            {
                                throw new DriverException("an element index is past its table");
                            }
                            var el = &table[index];
                            output.Write($"element {el->graph} {el->label} {Hex(el->key, el->key_len)}\n");
                            break;
                        }
                        case CROSSDB_LAYOUT_HANDLE:
                        {
                            var handle = *(ulong*)(col->data + r * 8);
                            byte* bytes;
                            ulong len;
                            if (crossdb_value_fetch(batch, handle, &bytes, &len) != CROSSDB_OK)
                            {
                                throw new DriverException("crossdb_value_fetch failed");
                            }
                            output.Write("value " + Hex(bytes, len) + "\n");
                            break;
                        }
                        default:
                            throw new DriverException("unknown layout");
                    }
                    if (ByText(col->type_code))
                    {
                        PutText(batch, c, r);
                    }
                }
            }
            if (crossdb_batch_release(batch) != CROSSDB_OK)
            {
                throw new DriverException("crossdb_batch_release failed");
            }
        }

        private void PutText(crossdb_batch* batch, uint column, ulong row)
        {
            ulong need;
            byte probe;
            var st = crossdb_value_text(batch, column, row, &probe, 0, &need);
            if (st != CROSSDB_OK && st != CROSSDB_INVALID_ARGUMENT)
            {
                throw new DriverException("crossdb_value_text failed");
            }
            var buf = new byte[need + 1];
            fixed (byte* p = buf)
            {
                if (crossdb_value_text(batch, column, row, p, need, &need) != CROSSDB_OK)
                {
                    throw new DriverException("crossdb_value_text failed with room");
                }
                output.Write("text " + Hex(p, need) + "\n");
            }
        }
    }

    private static bool ByText(byte typeCode) => typeCode is TypeInt128 or TypeInt256 or TypeUint128
        or TypeUint256 or TypeDecimal or TypeFloat16 or TypeFloat128 or TypeFloat256;

    private static string Hex(byte* bytes, ulong len) =>
        len == 0 ? "-" : Convert.ToHexStringLower(new ReadOnlySpan<byte>(bytes, checked((int)len)));

    /// <summary>Decodes lowercase hex, or <c>-</c> for no bytes.</summary>
    private static byte[] Unhex(string s)
    {
        if (s == "-")
        {
            return [];
        }
        if (s.Length % 2 != 0 || s.Any(c => c is not (>= '0' and <= '9' or >= 'a' and <= 'f')))
        {
            throw new DriverException("bad hex");
        }
        return Convert.FromHexString(s);
    }

    private static uint Number(string s) =>
        uint.TryParse(s, System.Globalization.NumberStyles.None, System.Globalization.CultureInfo.InvariantCulture,
            out var v)
            ? v
            : throw new DriverException("bad number");
}
