namespace Crossdock.Rpc.Tests;

/// <summary>Framing, timeouts and statuses: the vectors of Rust's <c>arch_wire::frame</c> tests.</summary>
public sealed class FrameTests
{
    private static List<byte[]> ReadAll(byte[] body, int max)
    {
        var d = new Deframer(max);
        d.Push(body);
        var all = new List<byte[]>();
        while (d.Next() is { } m)
        {
            all.Add(m);
        }

        d.Finish();
        return all;
    }

    [Fact]
    public void Messages_round_trip_through_the_prefix()
    {
        byte[] body = [.. Frame.Message("ab"u8), .. Frame.Message([])];
        Assert.Equal(new byte[] { 0, 0, 0, 0, 2, (byte)'a', (byte)'b', 0, 0, 0, 0, 0 }, body);
        var all = ReadAll(body, 10);
        Assert.Equal(2, all.Count);
        Assert.Equal("ab"u8.ToArray(), all[0]);
        Assert.Empty(all[1]);
    }

    [Theory]
    [InlineData(new byte[] { 1, 0, 0, 0, 0 }, RpcStatus.Unimplemented)]
    [InlineData(new byte[] { 2, 0, 0, 0, 0 }, RpcStatus.Internal)]
    [InlineData(new byte[] { 0, 0, 0, 0, 5 }, RpcStatus.ResourceExhausted)]
    [InlineData(new byte[] { 0, 0, 0, 0, 2, 1 }, RpcStatus.Internal)]
    [InlineData(new byte[] { 0, 0 }, RpcStatus.Internal)]
    public void Bad_prefixes_have_their_statuses(byte[] body, RpcStatus want)
    {
        var e = Assert.Throws<RpcException>(() => ReadAll(body, 4));
        Assert.Equal(want, e.Status);
    }

    [Fact]
    public void An_oversized_length_fails_before_its_bytes_arrive()
    {
        var d = new Deframer(4);
        d.Push([0, 0, 0, 1, 0]);
        Assert.Equal(RpcStatus.ResourceExhausted, Assert.Throws<RpcException>(() => d.Next()).Status);
    }

    [Fact]
    public void A_message_split_across_pushes_is_read_whole()
    {
        var d = new Deframer(10);
        d.Push([0, 0, 0]);
        Assert.Null(d.Next());
        d.Push([0, 2, (byte)'a']);
        Assert.Null(d.Next());
        d.Push([(byte)'b']);
        Assert.Equal("ab"u8.ToArray(), d.Next());
        d.Finish();
    }

    [Fact]
    public void Timeouts_follow_the_grammar()
    {
        Assert.Equal(TimeSpan.FromSeconds(1), Frame.ParseTimeout("1S"));
        // 99,999,999 ns rounds up to whole 100 ns ticks, so the deadline is never shorter than asked.
        Assert.Equal(TimeSpan.FromTicks(1_000_000), Frame.ParseTimeout("99999999n"));
        Assert.Equal(TimeSpan.FromTicks(1), Frame.ParseTimeout("1n"));
        Assert.Equal(TimeSpan.FromHours(2), Frame.ParseTimeout("2H"));
        foreach (var bad in new[] { "", "S", "1", "123456789m", "1s", "-1S", "1.5S", " 1S" })
        {
            Assert.True(Frame.ParseTimeout(bad) is null, bad);
        }

        Assert.Equal("1500000u", Frame.FormatTimeout(TimeSpan.FromMilliseconds(1500)));
        Assert.Equal("1000000m", Frame.FormatTimeout(TimeSpan.FromSeconds(1000)));
        Assert.Equal("100001u", Frame.FormatTimeout(TimeSpan.FromTicks(1_000_001)));
        Assert.Equal("6666667M", Frame.FormatTimeout(TimeSpan.FromSeconds(400_000_000)));
    }

    [Fact]
    public void Statuses_have_names_and_problem_codes()
    {
        Assert.Equal("DEADLINE_EXCEEDED", StatusText.Name(RpcStatus.DeadlineExceeded));
        Assert.Equal("rpc-deadline-exceeded", StatusText.ProblemCode(RpcStatus.DeadlineExceeded));
        Assert.Null(StatusText.Name((RpcStatus)17));
        Assert.Equal("rpc-unknown", StatusText.ProblemCode((RpcStatus)17));
    }

    [Theory]
    [InlineData(0x8L, RpcStatus.Cancelled)]
    [InlineData(0x7L, RpcStatus.Unavailable)]
    [InlineData(0x2L, RpcStatus.Internal)]
    public void A_reset_maps_as_grpc_says(long code, RpcStatus want) => Assert.Equal(want, StatusText.ResetStatus(code));

    [Fact]
    public void Grpc_message_is_percent_encoded()
    {
        Assert.Equal("a%25 b%C3%A9%0A", StatusText.PercentEncode("a% bé\n"));
        Assert.Equal("a% bé\n", StatusText.PercentDecode("a%25 b%C3%A9%0A"));
        Assert.Equal("100%", StatusText.PercentDecode("100%"));
        Assert.Equal("%zz", StatusText.PercentDecode("%zz"));
        Assert.Equal("\uFFFD", StatusText.PercentDecode("%FF"));
    }
}

/// <summary>Metadata: the vectors of Rust's <c>arch_wire::meta</c> tests.</summary>
public sealed class MetadataTests
{
    [Fact]
    public void A_traceparent_is_read_strictly()
    {
        const string s = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        var t = TraceParent.Parse(s)!;
        Assert.Equal(1, t.Flags);
        Assert.Equal(s, t.Text);
        foreach (var bad in new[]
                 {
                     "01-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
                     "00-4BF92F3577B34DA6A3CE929D0E0E4736-00f067aa0ba902b7-01",
                     "00-00000000000000000000000000000000-00f067aa0ba902b7-01",
                     "00-4bf92f3577b34da6a3ce929d0e0e4736-0000000000000000-01",
                     "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01-",
                     "",
                 })
        {
            Assert.True(TraceParent.Parse(bad) is null, bad);
        }
    }

    [Fact]
    public void Priority_follows_rfc_9218()
    {
        Assert.Equal(RpcPriority.Default, RpcPriority.Parse(""));
        Assert.Equal(new RpcPriority(5, true), RpcPriority.Parse("u=5, i"));
        Assert.Equal(new RpcPriority(0, false), RpcPriority.Parse("i=?0, u=0"));

        // Unknown parameters and out-of-range values are ignored.
        Assert.Equal(RpcPriority.Default, RpcPriority.Parse("u=9, x=(a b);q=1, y=\"s\""));
        Assert.Equal(new RpcPriority(1, false), RpcPriority.Parse("u=1;a=2"));

        // A repeated key keeps its last value.
        Assert.Equal(2, RpcPriority.Parse("u=1, u=2").Urgency);

        // A malformed field reads as the defaults.
        foreach (var bad in new[] { "u=1,", "U=1", "u=1 i", "u=", "u=\"x", ", u=1" })
        {
            Assert.True(RpcPriority.Parse(bad) == RpcPriority.Default, bad);
        }

        foreach (var p in new[] { RpcPriority.Default, new RpcPriority(0, true), new RpcPriority(3, true) })
        {
            Assert.Equal(p, RpcPriority.Parse(p.Text ?? ""));
        }
    }

    [Fact]
    public void An_idempotency_key_is_a_lowercase_uuid_string()
    {
        var k = Guid.Parse("0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a70");
        var t = RpcMetadata.IdempotencyKeyText(k);
        Assert.Equal("\"0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a70\"", t);
        Assert.Equal(k, RpcMetadata.ParseIdempotencyKey(t));
        Assert.Equal(k, RpcMetadata.ParseIdempotencyKey($" {t} "));
        foreach (var bad in new[]
                 {
                     "0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a70",
                     "\"0192F8A0-7B1C-7CC3-9A4E-2F1D3C5B6A70\"",
                     "\"0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a7\"",
                     "\"0192f8a0-7b1c-7cc3-9a4e-2f1d3c5b6a70\";a=1",
                 })
        {
            Assert.True(RpcMetadata.ParseIdempotencyKey(bad) is null, bad);
        }
    }

    [Fact]
    public void An_identity_is_at_most_4_kib()
    {
        Assert.NotNull(RpcMetadata.ParseIdentity(new byte[RpcMetadata.MaxIdentityBytes]));
        Assert.Null(RpcMetadata.ParseIdentity(new byte[RpcMetadata.MaxIdentityBytes + 1]));
    }
}

/// <summary>The ambient scope: deadlines only shrink, and metadata flows to nested calls.</summary>
public sealed class ScopeTests
{
    [Fact]
    public void A_nested_deadline_never_extends_the_outer_one()
    {
        Assert.Null(RpcScope.Current.Deadline);
        using (RpcScope.Begin(TimeSpan.FromSeconds(1)))
        {
            var outer = RpcScope.Current.Deadline!.Value;
            using (RpcScope.Begin(TimeSpan.FromHours(1)))
            {
                Assert.Equal(outer, RpcScope.Current.Deadline);
            }

            using (RpcScope.Begin(TimeSpan.FromMilliseconds(1)))
            {
                Assert.True(RpcScope.Current.Deadline!.Value.Remaining < outer.Remaining);
            }

            Assert.Equal(outer, RpcScope.Current.Deadline);
        }

        Assert.Null(RpcScope.Current.Deadline);
    }

    [Fact]
    public async Task Metadata_flows_across_awaits_and_is_kept_when_not_given()
    {
        var m = RpcMetadata.Empty with { Identity = "alice"u8.ToArray() };
        using (RpcScope.Begin(metadata: m))
        {
            await Task.Yield();
            using (RpcScope.Begin(TimeSpan.FromSeconds(5)))
            {
                await Task.Run(() => Assert.Same(m, RpcScope.Current.Metadata));
            }
        }

        Assert.Same(RpcMetadata.Empty, RpcScope.Current.Metadata);
    }
}

/// <summary>The JSON reader and writer (decision 48).</summary>
public sealed class JsonTests
{
    [Theory]
    [InlineData("{\"a\":[1,-0,1.5e3,true,false,null,\"\\u00e9\\n\"]}")]
    [InlineData("[]")]
    [InlineData("\"\\ud83d\\ude00\"")]
    public void Valid_json_parses(string text) => Json.Parse(System.Text.Encoding.UTF8.GetBytes(text), 64, 1 << 20);

    [Theory]
    [InlineData("")]
    [InlineData("{")]
    [InlineData("[1,]")]
    [InlineData("01")]
    [InlineData("{\"a\":1,\"a\":2}")]
    [InlineData("\"\\ud83d\"")]
    [InlineData("1 2")]
    [InlineData("NaN")]
    public void Invalid_json_is_refused(string text) =>
        Assert.Throws<JsonParseException>(() => Json.Parse(System.Text.Encoding.UTF8.GetBytes(text), 64, 1 << 20));

    [Fact]
    public void Nesting_deeper_than_the_limit_is_refused()
    {
        var deep = new string('[', 5) + new string(']', 5);
        Json.Parse(System.Text.Encoding.UTF8.GetBytes(deep), 5, 1 << 20);
        Assert.Throws<JsonParseException>(() => Json.Parse(System.Text.Encoding.UTF8.GetBytes(deep), 4, 1 << 20));
    }
}
