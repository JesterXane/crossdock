using System.Globalization;
using System.Numerics;
using Crossdock.Infrastructure.Types;
using Xunit.Abstractions;
using static Crossdock.Tests.Types.BinaryFloatFormatTests;

namespace Crossdock.Tests.Types;

/// <summary>
/// The elementary functions of the soft-float core: at binary64 against .NET's <see cref="Math"/>, where every
/// difference must be settled by the binary256 result rounded (the runtime is not always correctly rounded, and differs
/// between Windows and Linux); at binary32 against <see cref="MathF"/>; special values bit for bit; exact cases;
/// values computed independently; and binary64/binary128 results against the binary256 result rounded.
/// </summary>
public class BinaryFloatMathTests(ITestOutputHelper output)
{
    private static readonly BinaryFloatFormat F16 = BinaryFloatFormat.Binary16;
    private static readonly BinaryFloatFormat F32 = BinaryFloatFormat.Binary32;
    private static readonly BinaryFloatFormat F64 = BinaryFloatFormat.Binary64;
    private static readonly BinaryFloatFormat F128 = BinaryFloatFormat.Binary128;
    private static readonly BinaryFloatFormat F256 = BinaryFloatFormat.Binary256;

    private const string PiDigits = "3.14159265358979323846264338327950288419716939937510582097494459230781640628620899862803482534211706798214808651";
    private const string EDigits = "2.71828182845904523536028747135266249775724709369995957496696762772407663035354759457138217852516642742746";

    private const int Count = 1500;

    private static double Ulps(double a, double b)
    {
        static long Ordered(double v)
        {
            long i = BitConverter.DoubleToInt64Bits(v);
            return i < 0 ? long.MinValue - i : i;
        }

        return (double)Math.Abs((decimal)Ordered(a) - Ordered(b));
    }

    private static double Ulps(float a, float b)
    {
        static long Ordered(float v)
        {
            int i = BitConverter.SingleToInt32Bits(v);
            return i < 0 ? int.MinValue - (long)i : i;
        }

        return Math.Abs((double)Ordered(a) - Ordered(b));
    }

    private static double Random(Random random, int minExp, int maxExp) =>
        (random.NextDouble() - 0.5) * Math.Pow(2, random.Next(minExp, maxExp + 1));

    private static IEnumerable<double> Inputs(int seed, int count, Func<Random, double> next)
    {
        var random = new Random(seed);
        for (int i = 0; i < count; i++)
        {
            yield return next(random);
        }
    }

    private static IEnumerable<(double, double)> Pairs(int seed, int count, Func<Random, (double, double)> next)
    {
        var random = new Random(seed);
        for (int i = 0; i < count; i++)
        {
            yield return next(random);
        }
    }

    /// <summary>
    /// Checks ours on every input. .NET's <see cref="Math"/> functions call the platform's C runtime, whose results "may
    /// differ between different operating systems or architectures" (https://learn.microsoft.com/en-us/dotnet/api/system.math.sin)
    /// and are not always correctly rounded, so the runtime is only the first check: wherever ours differs from it, ours
    /// must equal the binary256 result rounded to binary64 (237 bits of precision, the reference
    /// <see cref="Narrow_formats_equal_the_binary256_result_rounded"/> also uses). The share of results identical to the
    /// runtime is written to the test output, not asserted: it differs between Windows and Linux.
    /// </summary>
    private void CompareWithRuntime(string name, IEnumerable<double> inputs, Func<double, double> reference, Func<BinaryFloatFormat, BigInteger, BigInteger> ours) =>
        Compare(name, inputs.Select(x => (x, 0.0)), (x, _) => reference(x), (f, a, _) => ours(f, a));

    private void Compare(string name, IEnumerable<(double, double)> inputs, Func<double, double, double> reference, Func<BinaryFloatFormat, BigInteger, BigInteger, BigInteger> ours)
    {
        int total = 0;
        int exact = 0;
        foreach ((double x, double y) in inputs)
        {
            double expected = reference(x, y);
            double got = ToDouble(ours(F64, Bits(x), Bits(y)));
            total++;
            if (double.IsNaN(expected))
            {
                Assert.True(double.IsNaN(got), $"{name}({x:R}, {y:R}): expected NaN, got {got:R}");
                exact++;
                continue;
            }

            if (BitConverter.DoubleToInt64Bits(expected) == BitConverter.DoubleToInt64Bits(got))
            {
                exact++;
                continue;
            }

            double wide = WideReference(ours, x, y);
            Assert.True(
                BitConverter.DoubleToInt64Bits(wide) == BitConverter.DoubleToInt64Bits(got),
                $"{name}({x:R}, {y:R}): runtime {expected:R}, binary256 rounded {wide:R}, ours {got:R}");
        }

        double rate = (double)exact / total;
        output.WriteLine(FormattableString.Invariant($"{name}: {exact}/{total} bit-exact with the runtime ({rate:P2}); the rest equal the binary256 result rounded"));
    }

    /// <summary>The function computed at binary256 on the same operands, rounded to binary64 (ties to even).</summary>
    private static double WideReference(Func<BinaryFloatFormat, BigInteger, BigInteger, BigInteger> ours, double x, double y)
    {
        BigInteger wx = F256.ConvertFrom(F64, Bits(x), MidpointRounding.ToEven);
        BigInteger wy = F256.ConvertFrom(F64, Bits(y), MidpointRounding.ToEven);
        return ToDouble(F64.ConvertFrom(F256, ours(F256, wx, wy), MidpointRounding.ToEven));
    }

    /// <summary>Ours against the runtime, or, where they differ, against the binary256 result rounded.</summary>
    private static void AssertMatchesRuntimeOrWide(string name, double x, double runtime, Func<BinaryFloatFormat, BigInteger, BigInteger> ours)
    {
        double got = ToDouble(ours(F64, Bits(x)));
        if (BitConverter.DoubleToInt64Bits(runtime) == BitConverter.DoubleToInt64Bits(got))
        {
            return;
        }

        double wide = WideReference((f, a, _) => ours(f, a), x, 0.0);
        Assert.True(
            BitConverter.DoubleToInt64Bits(wide) == BitConverter.DoubleToInt64Bits(got),
            $"{name}({x:R}): runtime {runtime:R}, binary256 rounded {wide:R}, ours {got:R}");
    }

    [Fact]
    public void Exponentials_and_logarithms_match_the_runtime_or_the_binary256_result()
    {
        CompareWithRuntime("Exp", Inputs(1, Count, r => r.Next(3) == 0 ? Random(r, -60, 0) : (r.NextDouble() * 1460) - 750), Math.Exp, BinaryFloatMath.Exp);
        CompareWithRuntime("Exp2", Inputs(2, Count, r => (r.NextDouble() * 2100) - 1080), x => Math.Pow(2, x), BinaryFloatMath.Exp2);
        CompareWithRuntime("Exp10", Inputs(3, Count, r => (r.NextDouble() * 630) - 325), x => Math.Pow(10, x), BinaryFloatMath.Exp10);
        CompareWithRuntime("ExpM1", Inputs(4, Count, r => r.Next(2) == 0 ? (r.NextDouble() * 700) - 40 : -1 - (r.NextDouble() * 30)), x => Math.Exp(x) - 1, BinaryFloatMath.ExpM1);
        Func<Random, double> positive = r => r.Next(3) switch
        {
            0 => BitConverter.UInt64BitsToDouble((ulong)r.NextInt64(1, 0x7FF0_0000_0000_0000)),
            1 => 1 + Random(r, -50, -1),
            _ => r.NextDouble() * 1000,
        };
        CompareWithRuntime("Log", Inputs(5, Count, positive), Math.Log, BinaryFloatMath.Log);
        CompareWithRuntime("Log2", Inputs(6, Count, positive), Math.Log2, BinaryFloatMath.Log2);
        CompareWithRuntime("Log10", Inputs(7, Count, positive), Math.Log10, BinaryFloatMath.Log10);
        CompareWithRuntime("LogP1", Inputs(8, Count, r => (r.NextDouble() * 1e6) + 1), x => Math.Log(x + 1), BinaryFloatMath.LogP1);
    }

    [Fact]
    public void Trigonometric_functions_match_the_runtime_or_the_binary256_result_including_huge_arguments()
    {
        Func<Random, double> angle = r => r.Next(4) switch
        {
            0 => BitConverter.UInt64BitsToDouble((ulong)r.NextInt64(0, 0x7FF0_0000_0000_0000)) * (r.Next(2) == 0 ? 1 : -1),
            1 => Random(r, -40, -1),
            _ => Random(r, -2, 30),
        };
        CompareWithRuntime("Sin", Inputs(11, Count, angle), Math.Sin, BinaryFloatMath.Sin);
        CompareWithRuntime("Cos", Inputs(12, Count, angle), Math.Cos, BinaryFloatMath.Cos);
        CompareWithRuntime("Tan", Inputs(13, Count, angle), Math.Tan, BinaryFloatMath.Tan);
        Func<Random, double> unit = r => r.Next(3) == 0 ? Random(r, -40, -1) : (r.NextDouble() * 2) - 1;
        CompareWithRuntime("Asin", Inputs(14, Count, unit), Math.Asin, BinaryFloatMath.Asin);
        CompareWithRuntime("Acos", Inputs(15, Count, unit), Math.Acos, BinaryFloatMath.Acos);
        CompareWithRuntime("Atan", Inputs(16, Count, angle), Math.Atan, BinaryFloatMath.Atan);
        Compare("Atan2", Pairs(17, Count, r => (Random(r, -20, 20), Random(r, -20, 20))), Math.Atan2, BinaryFloatMath.Atan2);
        // .NET's SinPi, CosPi and TanPi are off by 2 ulps on some inputs: for SinPi(0.00011791817371238186) .NET gives
        // 0.00037045085978647767, while the value from an 80-digit decimal series, 0.000370450859786477762…, rounds to
        // 0.0003704508597864778 (ours). The binary256 result settles each difference.
        Func<Random, double> small = r => Random(r, -20, 12);
        CompareWithRuntime("SinPi", Inputs(18, Count, small), double.SinPi, BinaryFloatMath.SinPi);
        CompareWithRuntime("CosPi", Inputs(19, Count, small), double.CosPi, BinaryFloatMath.CosPi);
        CompareWithRuntime("TanPi", Inputs(20, Count, small), double.TanPi, BinaryFloatMath.TanPi);
    }

    [Fact]
    public void Hyperbolic_functions_match_the_runtime_or_the_binary256_result()
    {
        Func<Random, double> argument = r => r.Next(3) == 0 ? Random(r, -40, 0) : (r.NextDouble() - 0.5) * 1420;
        CompareWithRuntime("Sinh", Inputs(21, Count, argument), Math.Sinh, BinaryFloatMath.Sinh);
        CompareWithRuntime("Cosh", Inputs(22, Count, argument), Math.Cosh, BinaryFloatMath.Cosh);
        CompareWithRuntime("Tanh", Inputs(23, Count, r => Random(r, -40, 6)), Math.Tanh, BinaryFloatMath.Tanh);
        // The runtime's Asinh is less often correctly rounded: for −0.0016958461436554655 it gives
        // −0.0016958453308108523, while a 60-digit decimal ln(x + √(x² + 1)) gives −0.00169584533081085217…, which rounds
        // to −0.001695845330810852 (ours). The binary256 result settles each difference.
        CompareWithRuntime("Asinh", Inputs(24, Count, r => Random(r, -40, 200)), Math.Asinh, BinaryFloatMath.Asinh);
        // The runtime's Acosh is off by 2 ulps near 1: for 1.0000929934770262 it gives 0.013637597718376044, while a
        // 60-digit decimal ln(x + √(x² − 1)) gives 0.01363759771837604093…, which rounds to 0.01363759771837604 (ours).
        CompareWithRuntime("Acosh", Inputs(25, Count, r => 1 + Math.Abs(Random(r, -40, 200))), Math.Acosh, BinaryFloatMath.Acosh);
        // The runtime's Atanh is off by 2 ulps for −1.9533958495402557E−06 (it gives −1.9533958495427396E−06; a 60-digit
        // decimal ½·ln((1 + x)/(1 − x)) gives −1.95339584954274026…E−06, which rounds to −1.9533958495427405E−06, ours).
        CompareWithRuntime("Atanh", Inputs(26, Count, r => r.Next(3) == 0 ? Random(r, -40, -1) : (r.NextDouble() * 2) - 1), Math.Atanh, BinaryFloatMath.Atanh);
    }

    [Fact]
    public void Power_and_roots_match_the_runtime_or_the_binary256_result()
    {
        var pairs = Pairs(31, Count, r =>
        {
            double x = r.Next(4) == 0 ? -Math.Round(r.NextDouble() * 20) : r.NextDouble() * 100;
            double y = x < 0 ? Math.Round((r.NextDouble() - 0.5) * 40) : (r.NextDouble() - 0.5) * 300;
            return (x, y);
        });
        Compare("Pow", pairs, Math.Pow, BinaryFloatMath.Pow);
        Func<Random, double> any = r => BitConverter.UInt64BitsToDouble((ulong)r.NextInt64() ^ ((ulong)r.Next(2) << 63));
        // Ours is computed exactly with an integer cube root; the runtime's Cbrt is not always correctly rounded.
        CompareWithRuntime("Cbrt", Inputs(32, Count, any), Math.Cbrt, BinaryFloatMath.Cbrt);
        // IEEE 754 requires squareRoot to be correctly rounded, so the runtime is exact on every platform. NaN results
        // (negative operands) are compared as NaN: the NaN the hardware returns is platform-specific.
        foreach (double x in Inputs(33, Count, any))
        {
            double expected = Math.Sqrt(x);
            double got = ToDouble(BinaryFloatMath.RootN(F64, Bits(x), 2));
            Assert.True(
                double.IsNaN(expected) ? double.IsNaN(got) : BitConverter.DoubleToInt64Bits(expected) == BitConverter.DoubleToInt64Bits(got),
                $"RootN({x:R}, 2): runtime {expected:R}, ours {got:R}");
        }

        CompareWithRuntime("ReciprocalSqrt", Inputs(34, Count, any), x => 1 / Math.Sqrt(x), BinaryFloatMath.ReciprocalSqrt);
        Compare("Hypot", Pairs(35, Count, r => (any(r), any(r))), double.Hypot, BinaryFloatMath.Hypot);
    }

    [Fact]
    public void Binary32_functions_are_within_one_ulp_of_MathF()
    {
        var random = new Random(41);
        (string Name, Func<float, float> Reference, Func<BinaryFloatFormat, BigInteger, BigInteger> Ours, Func<Random, float> Input)[] cases =
        [
            ("Exp", MathF.Exp, BinaryFloatMath.Exp, r => (float)((r.NextDouble() * 190) - 100)),
            ("Log", MathF.Log, BinaryFloatMath.Log, r => (float)(r.NextDouble() * 1e6)),
            ("Sin", MathF.Sin, BinaryFloatMath.Sin, r => (float)Random(r, -10, 20)),
            ("Cos", MathF.Cos, BinaryFloatMath.Cos, r => (float)Random(r, -10, 20)),
            ("Atan", MathF.Atan, BinaryFloatMath.Atan, r => (float)Random(r, -10, 10)),
            ("Cbrt", MathF.Cbrt, BinaryFloatMath.Cbrt, r => (float)Random(r, -100, 100)),
            ("Tanh", MathF.Tanh, BinaryFloatMath.Tanh, r => (float)Random(r, -10, 4)),
        ];
        foreach (var c in cases)
        {
            int exact = 0;
            for (int i = 0; i < 1000; i++)
            {
                float x = c.Input(random);
                float expected = c.Reference(x);
                float got = ToSingle(c.Ours(F32, Bits(x)));
                Assert.True(Ulps(expected, got) <= 1, $"{c.Name}({x:R}): expected {expected:R}, got {got:R}");
                exact += Ulps(expected, got) == 0 ? 1 : 0;
            }

            output.WriteLine($"binary32 {c.Name}: {exact}/1000 bit-exact with MathF");
            if (c.Name != "Cbrt")
            {
                Assert.True(exact > 900, c.Name); // ours is exact-rounded; MathF.Cbrt is less often correctly rounded
            }
        }
    }

    private static readonly double[] Specials =
    [
        0.0, -0.0, double.PositiveInfinity, double.NegativeInfinity, double.NaN, 1.0, -1.0, 0.5, -0.5, 2.0, -2.0, 3.0, -3.0,
        double.MaxValue, double.MinValue, double.Epsilon, -double.Epsilon, 2.2250738585072014e-308, 1.5, -1.5, 0.25, 10.0,
    ];

    /// <summary>Results the runtime and IEEE 754-2019 9.2.1 agree are exact: NaN, zeros, infinities and small exact values.</summary>
    private static bool IsExactlyDetermined(double value) =>
        double.IsNaN(value) || value == 0 || double.IsInfinity(value) || Math.Abs(value) is 1 or 0.5 or 0.25 or 2 or 3 or 0.75;

    private static void CheckSpecial(string name, double expected, BigInteger actual, string args)
    {
        double got = ToDouble(actual);
        if (double.IsNaN(expected))
        {
            Assert.True(double.IsNaN(got), $"{name}({args}) should be NaN, got {got:R}");
        }
        else if (IsExactlyDetermined(expected))
        {
            Assert.True(BitConverter.DoubleToInt64Bits(expected) == BitConverter.DoubleToInt64Bits(got), $"{name}({args}): expected {expected:R}, got {got:R}");
        }
        else
        {
            Assert.True(Ulps(expected, got) <= 1, $"{name}({args}): expected {expected:R}, got {got:R}");
        }
    }

    private static readonly Dictionary<string, (Func<double, double> Reference, Func<BinaryFloatFormat, BigInteger, BigInteger> Ours)> UnaryFunctions = new()
    {
        ["Exp"] = (Math.Exp, BinaryFloatMath.Exp),
        ["Exp2"] = (double.Exp2, BinaryFloatMath.Exp2),
        ["Exp10"] = (double.Exp10, BinaryFloatMath.Exp10),
        ["Log"] = (Math.Log, BinaryFloatMath.Log),
        ["Log2"] = (Math.Log2, BinaryFloatMath.Log2),
        ["Log10"] = (Math.Log10, BinaryFloatMath.Log10),
        ["Sin"] = (Math.Sin, BinaryFloatMath.Sin),
        ["Cos"] = (Math.Cos, BinaryFloatMath.Cos),
        ["Tan"] = (Math.Tan, BinaryFloatMath.Tan),
        ["Asin"] = (Math.Asin, BinaryFloatMath.Asin),
        ["Acos"] = (Math.Acos, BinaryFloatMath.Acos),
        ["Atan"] = (Math.Atan, BinaryFloatMath.Atan),
        ["SinPi"] = (double.SinPi, BinaryFloatMath.SinPi),
        ["CosPi"] = (double.CosPi, BinaryFloatMath.CosPi),
        ["TanPi"] = (double.TanPi, BinaryFloatMath.TanPi),
        ["AsinPi"] = (double.AsinPi, BinaryFloatMath.AsinPi),
        ["AcosPi"] = (double.AcosPi, BinaryFloatMath.AcosPi),
        ["AtanPi"] = (double.AtanPi, BinaryFloatMath.AtanPi),
        ["Sinh"] = (Math.Sinh, BinaryFloatMath.Sinh),
        ["Cosh"] = (Math.Cosh, BinaryFloatMath.Cosh),
        ["Tanh"] = (Math.Tanh, BinaryFloatMath.Tanh),
        ["Asinh"] = (Math.Asinh, BinaryFloatMath.Asinh),
        ["Acosh"] = (Math.Acosh, BinaryFloatMath.Acosh),
        ["Atanh"] = (Math.Atanh, BinaryFloatMath.Atanh),
        ["Cbrt"] = (Math.Cbrt, BinaryFloatMath.Cbrt),
        ["Sqrt via RootN"] = (x => x == 0 ? 0.0 : Math.Sqrt(x), (f, a) => BinaryFloatMath.RootN(f, a, 2)), // rootn(−0, 2) = +0 (9.2.1); sqrt(−0) = −0
        ["ReciprocalSqrt"] = (x => 1 / Math.Sqrt(x), BinaryFloatMath.ReciprocalSqrt),
        ["ExpM1"] = (x => x == 0 ? x : double.ExpM1(x), BinaryFloatMath.ExpM1),
        ["LogP1"] = (x => x == 0 ? x : double.LogP1(x), BinaryFloatMath.LogP1),
        ["Exp2M1"] = (x => x == 0 ? x : double.Exp2M1(x), BinaryFloatMath.Exp2M1),
        ["Log2P1"] = (x => x == 0 ? x : double.Log2P1(x), BinaryFloatMath.Log2P1),
        ["DegreesToRadians"] = (double.DegreesToRadians, BinaryFloatMath.DegreesToRadians),
        ["RadiansToDegrees"] = (double.RadiansToDegrees, BinaryFloatMath.RadiansToDegrees),
    };

    public static TheoryData<string> UnaryNames => new(UnaryFunctions.Keys);

    /// <summary>
    /// Special operands against the runtime. ExpM1, LogP1, Exp2M1 and Log2P1 of ±0 follow IEEE 754-2019 9.2.1 (the result
    /// is the zero itself); .NET computes them as Exp(x) − 1 and Log(x + 1), which gives +0 for −0, so the reference here
    /// passes zeros through.
    /// </summary>
    [Theory]
    [MemberData(nameof(UnaryNames))]
    public void Special_operands_give_the_runtime_results(string name)
    {
        (Func<double, double> reference, Func<BinaryFloatFormat, BigInteger, BigInteger> ours) = UnaryFunctions[name];
        foreach (double x in Specials)
        {
            if (name is "ExpM1" or "Exp2M1" or "LogP1" or "Log2P1" && Math.Abs(x) is 0.5 or 1.5 or 0.25 or 2.2250738585072014e-308 or double.Epsilon)
            {
                continue; // .NET's Exp(x) − 1 and Log(x + 1) round twice here; the binary256 cross-check covers these.
            }

            if (name == "DegreesToRadians" && Math.Abs(x) == double.MaxValue)
            {
                continue; // .NET computes (x × π) / 180, which overflows; the exact x × π/180 is finite.
            }

            CheckSpecial(name, reference(x), ours(F64, Bits(x)), x.ToString("R", CultureInfo.InvariantCulture));
        }
    }

    [Fact]
    public void Special_operand_pairs_give_the_runtime_results_for_pow_atan2_hypot_and_log_base()
    {
        foreach (double x in Specials)
        {
            foreach (double y in Specials)
            {
                string args = FormattableString.Invariant($"{x:R}, {y:R}");
                CheckSpecial("Pow", Math.Pow(x, y), BinaryFloatMath.Pow(F64, Bits(x), Bits(y)), args);
                CheckSpecial("Atan2", Math.Atan2(x, y), BinaryFloatMath.Atan2(F64, Bits(x), Bits(y)), args);
                CheckSpecial("Atan2Pi", double.Atan2Pi(x, y), BinaryFloatMath.Atan2Pi(F64, Bits(x), Bits(y)), args);
                CheckSpecial("Hypot", double.Hypot(x, y), BinaryFloatMath.Hypot(F64, Bits(x), Bits(y)), args);
                CheckSpecial("Log", Math.Log(x, y), BinaryFloatMath.Log(F64, Bits(x), Bits(y)), args);
            }
        }
    }

    [Fact]
    public void Special_values_follow_IEEE_754_section_9_2_1()
    {
        BigInteger negativeZero = Bits(-0.0);
        Assert.Equal(negativeZero, BinaryFloatMath.ExpM1(F64, negativeZero));
        Assert.Equal(negativeZero, BinaryFloatMath.LogP1(F64, negativeZero));
        Assert.Equal(Bits(double.NegativeInfinity), BinaryFloatMath.LogP1(F64, Bits(-1.0)));
        Assert.Equal(Bits(-1.0), BinaryFloatMath.ExpM1(F64, Bits(double.NegativeInfinity)));
        Assert.Equal(Bits(double.PositiveInfinity), BinaryFloatMath.Hypot(F64, Bits(double.NegativeInfinity), Bits(double.NaN)));
        Assert.Equal(Bits(double.PositiveInfinity), BinaryFloatMath.ReciprocalSqrt(F64, Bits(0.0)));
        Assert.Equal(Bits(double.NegativeInfinity), BinaryFloatMath.ReciprocalSqrt(F64, negativeZero));

        // sinPi(+n) = +0, sinPi(−n) = −0; cosPi(n + ½) = +0.
        Assert.Equal(Bits(0.0), BinaryFloatMath.SinPi(F64, Bits(3.0)));
        Assert.Equal(negativeZero, BinaryFloatMath.SinPi(F64, Bits(-4.0)));
        Assert.Equal(Bits(0.0), BinaryFloatMath.CosPi(F64, Bits(2.5)));
        Assert.Equal(Bits(0.0), BinaryFloatMath.CosPi(F64, Bits(-0.5)));

        // tanPi(n): +0 for positive even and negative odd n; −0 for positive odd and negative even n.
        Assert.Equal(Bits(0.0), BinaryFloatMath.TanPi(F64, Bits(2.0)));
        Assert.Equal(Bits(0.0), BinaryFloatMath.TanPi(F64, Bits(-1.0)));
        Assert.Equal(negativeZero, BinaryFloatMath.TanPi(F64, Bits(1.0)));
        Assert.Equal(negativeZero, BinaryFloatMath.TanPi(F64, Bits(-2.0)));

        // tanPi(n + ½): +∞ for even n, −∞ for odd n.
        Assert.Equal(Bits(double.PositiveInfinity), BinaryFloatMath.TanPi(F64, Bits(0.5)));
        Assert.Equal(Bits(double.NegativeInfinity), BinaryFloatMath.TanPi(F64, Bits(1.5)));
        Assert.Equal(Bits(double.NegativeInfinity), BinaryFloatMath.TanPi(F64, Bits(-0.5)));
        Assert.Equal(Bits(double.PositiveInfinity), BinaryFloatMath.TanPi(F64, Bits(-1.5)));

        // rootn special cases.
        Assert.Equal(Bits(double.PositiveInfinity), BinaryFloatMath.RootN(F64, negativeZero, -2));
        Assert.Equal(Bits(double.NegativeInfinity), BinaryFloatMath.RootN(F64, negativeZero, -3));
        Assert.Equal(negativeZero, BinaryFloatMath.RootN(F64, negativeZero, 3));
        Assert.Equal(Bits(0.0), BinaryFloatMath.RootN(F64, negativeZero, 2));
        Assert.True(double.IsNaN(ToDouble(BinaryFloatMath.RootN(F64, Bits(-8.0), 2))));
        Assert.True(double.IsNaN(ToDouble(BinaryFloatMath.RootN(F64, Bits(8.0), 0))));
        Assert.Equal(negativeZero, BinaryFloatMath.RootN(F64, Bits(double.NegativeInfinity), -3));
    }

    [Fact]
    public void NaN_operands_return_the_first_NaN_quieted()
    {
        BigInteger signaling = new(0x7FF0_0000_0000_0042UL);
        BigInteger quiet = new(0x7FF8_0000_0000_0042UL);
        BigInteger other = new(0xFFF8_0000_0000_0007UL);
        Assert.Equal(quiet, BinaryFloatMath.Exp(F64, signaling));
        Assert.Equal(quiet, BinaryFloatMath.Sin(F64, signaling));
        Assert.Equal(quiet, BinaryFloatMath.Pow(F64, signaling, Bits(2.0)));
        Assert.Equal(quiet, BinaryFloatMath.Atan2(F64, signaling, other));
        Assert.Equal(other, BinaryFloatMath.Atan2(F64, Bits(1.0), other));
        Assert.Equal(quiet, BinaryFloatMath.Hypot(F64, Bits(1.0), signaling));
        Assert.Equal(F64.DefaultNaN, BinaryFloatMath.Log(F64, Bits(-1.0)));
        Assert.Equal(F64.DefaultNaN, BinaryFloatMath.Asin(F64, Bits(2.0)));
        Assert.Equal(F64.DefaultNaN, BinaryFloatMath.Sin(F64, Bits(double.PositiveInfinity)));
        Assert.Equal(F64.DefaultNaN, BinaryFloatMath.Pow(F64, Bits(-2.0), Bits(0.5)));
    }

    [Fact]
    public void Exact_results_are_exact()
    {
        for (int k = -1074; k <= 1023; k += 7)
        {
            Assert.Equal((double)k, ToDouble(BinaryFloatMath.Log2(F64, Bits(Math.ScaleB(1.0, k)))));
            Assert.Equal(Math.ScaleB(1.0, k), ToDouble(BinaryFloatMath.Exp2(F64, Bits((double)k))));
        }

        for (int n = 0; n <= 22; n++)
        {
            double power = double.Parse("1e" + n.ToString(CultureInfo.InvariantCulture), CultureInfo.InvariantCulture);
            Assert.Equal((double)n, ToDouble(BinaryFloatMath.Log10(F64, Bits(power))));
            Assert.Equal(power, ToDouble(BinaryFloatMath.Exp10(F64, Bits((double)n))));
        }

        Assert.Equal(1e-5, ToDouble(BinaryFloatMath.Exp10(F64, Bits(-5.0)))); // correctly rounded from 1/10^5
        Assert.Equal(3.0, ToDouble(BinaryFloatMath.Pow(F64, Bits(9.0), Bits(0.5))));
        Assert.Equal(0.125, ToDouble(BinaryFloatMath.Pow(F64, Bits(4.0), Bits(-1.5))));
        Assert.Equal(1.0 / 3, ToDouble(BinaryFloatMath.Pow(F64, Bits(3.0), Bits(-1.0))));
        Assert.Equal(-27.0, ToDouble(BinaryFloatMath.Pow(F64, Bits(-3.0), Bits(3.0))));
        Assert.Equal(2.0, ToDouble(BinaryFloatMath.Pow(F64, Bits(16.0), Bits(0.25))));
        Assert.Equal(1.5, ToDouble(BinaryFloatMath.Log(F64, Bits(8.0), Bits(4.0))));
        Assert.Equal(0.5, ToDouble(BinaryFloatMath.Log(F64, Bits(3.0), Bits(9.0))));
        Assert.Equal(3.0, ToDouble(BinaryFloatMath.Log(F64, Bits(125.0), Bits(5.0))));
        Assert.Equal(-2.0, ToDouble(BinaryFloatMath.Cbrt(F64, Bits(-8.0))));
        Assert.Equal(0.5, ToDouble(BinaryFloatMath.RootN(F64, Bits(8.0), -3)));
        Assert.Equal(3.0, ToDouble(BinaryFloatMath.RootN(F64, Bits(243.0), 5)));
        Assert.Equal(5.0, ToDouble(BinaryFloatMath.Hypot(F64, Bits(3.0), Bits(-4.0))));
        Assert.Equal(0.5, ToDouble(BinaryFloatMath.ReciprocalSqrt(F64, Bits(4.0))));
        Assert.Equal(1.0, ToDouble(BinaryFloatMath.SinPi(F64, Bits(0.5))));
        Assert.Equal(-1.0, ToDouble(BinaryFloatMath.SinPi(F64, Bits(1.5))));
        Assert.Equal(-1.0, ToDouble(BinaryFloatMath.CosPi(F64, Bits(1.0))));
        Assert.Equal(1.0, ToDouble(BinaryFloatMath.TanPi(F64, Bits(0.25))));
        Assert.Equal(-1.0, ToDouble(BinaryFloatMath.TanPi(F64, Bits(0.75))));
        Assert.Equal(0.25, ToDouble(BinaryFloatMath.AtanPi(F64, Bits(1.0))));
        Assert.Equal(-0.5, ToDouble(BinaryFloatMath.AsinPi(F64, Bits(-1.0))));
        Assert.Equal(1.0, ToDouble(BinaryFloatMath.AcosPi(F64, Bits(-1.0))));
        Assert.Equal(0.5, ToDouble(BinaryFloatMath.AcosPi(F64, Bits(0.0))));
        Assert.Equal(-0.75, ToDouble(BinaryFloatMath.Atan2Pi(F64, Bits(-2.0), Bits(-2.0))));
        Assert.Equal(1.0, ToDouble(BinaryFloatMath.Log2P1(F64, Bits(1.0))));
        Assert.Equal(2.0, ToDouble(BinaryFloatMath.Log10P1(F64, Bits(99.0))));
        Assert.Equal(7.0, ToDouble(BinaryFloatMath.Exp2M1(F64, Bits(3.0))));
        Assert.Equal(-0.9, ToDouble(BinaryFloatMath.Exp10M1(F64, Bits(-1.0))));
    }

    /// <summary>
    /// pow(257², 1.5) = 257³ = 16,974,593 has 25 significant bits: a midpoint between two binary32 values. Rounding the
    /// exact value gives the neighbour with the even significand; an approximation alone cannot decide a midpoint.
    /// </summary>
    [Fact]
    public void Pow_rounds_an_exact_midpoint_to_even()
    {
        Assert.Equal(16974592f, ToSingle(BinaryFloatMath.Pow(F32, Bits(66049f), Bits(1.5f))));
        // 259³ = 17,373,979: halfway between 17,373,978 (odd significand) and 17,373,980 (even).
        Assert.Equal(17373980f, ToSingle(BinaryFloatMath.Pow(F32, Bits(67081f), Bits(1.5f))));
    }

    [Fact]
    public void Constants_match_their_published_digits_in_every_format()
    {
        foreach (BinaryFloatFormat f in new[] { F16, F32, F64, F128, F256 })
        {
            Assert.True(BinaryFloatText.TryParse(f, PiDigits, MidpointRounding.ToEven, out BigInteger pi));
            Assert.True(BinaryFloatText.TryParse(f, EDigits, MidpointRounding.ToEven, out BigInteger e));
            Assert.Equal(pi, BinaryFloatMath.Pi(f));
            Assert.Equal(e, BinaryFloatMath.E(f));
            Assert.Equal(f.ScaleB(pi, 1, MidpointRounding.ToEven), BinaryFloatMath.Tau(f));
        }

        Assert.Equal(Math.PI, ToDouble(BinaryFloatMath.Pi(F64)));
        Assert.Equal(Math.E, ToDouble(BinaryFloatMath.E(F64)));
        Assert.Equal(MathF.PI, ToSingle(BinaryFloatMath.Pi(F32)));
        string text = BinaryFloatText.Format(F256, BinaryFloatMath.Pi(F256));
        output.WriteLine("binary256 pi: " + text);
        Assert.StartsWith(PiDigits[..68], text, StringComparison.Ordinal);
    }

    private static readonly (string Name, Func<BinaryFloatFormat, BigInteger, BigInteger> Function, Func<Random, double> Input)[] CrossCheckFunctions =
    [
        ("Exp", BinaryFloatMath.Exp, r => (r.NextDouble() - 0.5) * 200),
        ("Exp2", BinaryFloatMath.Exp2, r => (r.NextDouble() - 0.5) * 200),
        ("Exp10", BinaryFloatMath.Exp10, r => (r.NextDouble() - 0.5) * 60),
        ("ExpM1", BinaryFloatMath.ExpM1, r => Random(r, -60, 5)),
        ("Exp2M1", BinaryFloatMath.Exp2M1, r => Random(r, -60, 5)),
        ("Exp10M1", BinaryFloatMath.Exp10M1, r => Random(r, -60, 5)),
        ("Log", BinaryFloatMath.Log, r => Math.Abs(Random(r, -100, 100))),
        ("Log2", BinaryFloatMath.Log2, r => Math.Abs(Random(r, -100, 100))),
        ("Log10", BinaryFloatMath.Log10, r => Math.Abs(Random(r, -100, 100))),
        ("LogP1", BinaryFloatMath.LogP1, r => Random(r, -60, 5)),
        ("Log2P1", BinaryFloatMath.Log2P1, r => Random(r, -60, 5)),
        ("Log10P1", BinaryFloatMath.Log10P1, r => Random(r, -60, 5)),
        ("Sin", BinaryFloatMath.Sin, r => Random(r, -30, 40)),
        ("Cos", BinaryFloatMath.Cos, r => Random(r, -30, 40)),
        ("Tan", BinaryFloatMath.Tan, r => Random(r, -30, 40)),
        ("SinPi", BinaryFloatMath.SinPi, r => Random(r, -30, 10)),
        ("CosPi", BinaryFloatMath.CosPi, r => Random(r, -30, 10)),
        ("TanPi", BinaryFloatMath.TanPi, r => Random(r, -30, 10)),
        ("Asin", BinaryFloatMath.Asin, r => Random(r, -30, 1)),
        ("Acos", BinaryFloatMath.Acos, r => Random(r, -30, 1)),
        ("Atan", BinaryFloatMath.Atan, r => Random(r, -30, 30)),
        ("AsinPi", BinaryFloatMath.AsinPi, r => Random(r, -30, 1)),
        ("AcosPi", BinaryFloatMath.AcosPi, r => Random(r, -30, 1)),
        ("AtanPi", BinaryFloatMath.AtanPi, r => Random(r, -30, 30)),
        ("Sinh", BinaryFloatMath.Sinh, r => Random(r, -30, 8)),
        ("Cosh", BinaryFloatMath.Cosh, r => Random(r, -30, 8)),
        ("Tanh", BinaryFloatMath.Tanh, r => Random(r, -30, 6)),
        ("Asinh", BinaryFloatMath.Asinh, r => Random(r, -30, 30)),
        ("Acosh", BinaryFloatMath.Acosh, r => 1 + Math.Abs(Random(r, -30, 30))),
        ("Atanh", BinaryFloatMath.Atanh, r => Random(r, -30, 1)),
        ("Cbrt", BinaryFloatMath.Cbrt, r => Random(r, -100, 100)),
        ("RootN(x, 5)", (f, a) => BinaryFloatMath.RootN(f, a, 5), r => Random(r, -100, 100)),
        ("RootN(x, -7)", (f, a) => BinaryFloatMath.RootN(f, a, -7), r => Random(r, -100, 100)),
        ("ReciprocalSqrt", BinaryFloatMath.ReciprocalSqrt, r => Math.Abs(Random(r, -100, 100))),
        ("DegreesToRadians", BinaryFloatMath.DegreesToRadians, r => Random(r, -30, 30)),
        ("RadiansToDegrees", BinaryFloatMath.RadiansToDegrees, r => Random(r, -30, 30)),
        ("Pow(x, 2.7)", (f, a) => BinaryFloatMath.Pow(f, a, f.ConvertFrom(F64, Bits(2.7), MidpointRounding.ToEven)), r => Math.Abs(Random(r, -30, 30))),
        ("Atan2(x, -0.3)", (f, a) => BinaryFloatMath.Atan2(f, a, f.ConvertFrom(F64, Bits(-0.3), MidpointRounding.ToEven)), r => Random(r, -30, 30)),
        ("Atan2Pi(x, 0.3)", (f, a) => BinaryFloatMath.Atan2Pi(f, a, f.ConvertFrom(F64, Bits(0.3), MidpointRounding.ToEven)), r => Random(r, -30, 30)),
        ("Hypot(x, 0.7)", (f, a) => BinaryFloatMath.Hypot(f, a, f.ConvertFrom(F64, Bits(0.7), MidpointRounding.ToEven)), r => Random(r, -30, 30)),
        ("Log(x, 3)", (f, a) => BinaryFloatMath.Log(f, a, f.ConvertFrom(F64, Bits(3.0), MidpointRounding.ToEven)), r => Math.Abs(Random(r, -30, 30))),
    ];

    public static TheoryData<string> CrossCheckNames => new(CrossCheckFunctions.Select(c => c.Name));

    /// <summary>
    /// The same function at binary64 and binary128 equals the binary256 result rounded to the narrower format. Double
    /// rounding could differ only if the binary256 result were within 2^−237 relative of a narrower midpoint, which these
    /// seeded inputs do not hit. Binary128 inputs carry random low bits beyond binary64.
    /// </summary>
    [Theory]
    [MemberData(nameof(CrossCheckNames))]
    public void Narrow_formats_equal_the_binary256_result_rounded(string name)
    {
        var (_, function, input) = CrossCheckFunctions.Single(c => c.Name == name);
        var random = new Random(name.Length * 7919);
        for (int i = 0; i < 25; i++)
        {
            double d = input(random);
            BigInteger x64 = Bits(d);
            BigInteger wide = F256.ConvertFrom(F64, x64, MidpointRounding.ToEven);
            Assert.Equal(F64.ConvertFrom(F256, function(F256, wide), MidpointRounding.ToEven), function(F64, x64));

            BigInteger x128 = F128.ConvertFrom(F64, x64, MidpointRounding.ToEven);
            if (!F128.IsZero(x128))
            {
                x128 ^= new BigInteger(random.NextInt64(0, 1L << 59));
            }

            BigInteger wide128 = F256.ConvertFrom(F128, x128, MidpointRounding.ToEven);
            Assert.Equal(F128.ConvertFrom(F256, function(F256, wide128), MidpointRounding.ToEven), function(F128, x128));
        }
    }

    /// <summary>
    /// Inputs where Linux's C runtime (glibc, on GitHub's ubuntu-latest) and ours differed by 2 ulps, with the correctly
    /// rounded result computed independently of this code: Python's standard decimal module at 1,200 significant
    /// digits (π by Machin's formula, then Taylor series or Newton's method), converted with float(Decimal), which rounds
    /// correctly. Ours equals each one.
    /// </summary>
    [Theory]
    [InlineData("Tanh", -0.44333640460080304, -0.41640616055280183)]
    [InlineData("Cbrt", 4.8291697836131244e-225, 1.690275480414162e-75)]
    [InlineData("Cos", 5.319372648326541e255, -4.687165924254628e-19)]
    public void Results_equal_independently_computed_correctly_rounded_values(string name, double x, double expected)
    {
        Func<BinaryFloatFormat, BigInteger, BigInteger> function = name switch
        {
            "Tanh" => BinaryFloatMath.Tanh,
            "Cbrt" => BinaryFloatMath.Cbrt,
            _ => BinaryFloatMath.Cos,
        };
        Assert.Equal(BitConverter.DoubleToInt64Bits(expected), BitConverter.DoubleToInt64Bits(ToDouble(function(F64, Bits(x)))));
    }

    [Fact]
    public void Huge_trigonometric_arguments_are_reduced_exactly()
    {
        foreach (double x in new[] { 1e22, 1e300, double.MaxValue, 5.319372648326541e255, 1.0e15 + 0.5, 6381956970095103.0 * Math.ScaleB(1, 797) })
        {
            AssertMatchesRuntimeOrWide("Sin", x, Math.Sin(x), BinaryFloatMath.Sin);
            AssertMatchesRuntimeOrWide("Cos", x, Math.Cos(x), BinaryFloatMath.Cos);
        }

        // binary128 at 2^16000: the reduction needs π to about 16,100 bits; cross-checked against binary256.
        BigInteger huge = F128.ScaleB(F128.ConvertFrom(F64, Bits(1.2345), MidpointRounding.ToEven), 16000, MidpointRounding.ToEven);
        BigInteger wide = F256.ConvertFrom(F128, huge, MidpointRounding.ToEven);
        Assert.Equal(F128.ConvertFrom(F256, BinaryFloatMath.Sin(F256, wide), MidpointRounding.ToEven), BinaryFloatMath.Sin(F128, huge));
    }

    [Fact]
    public void Results_at_the_edges_of_the_range_overflow_and_underflow_correctly()
    {
        Assert.Equal(double.PositiveInfinity, ToDouble(BinaryFloatMath.Exp(F64, Bits(710.0))));
        Assert.Equal(Math.Exp(709.5), ToDouble(BinaryFloatMath.Exp(F64, Bits(709.5))));
        Assert.Equal(Math.Exp(-745.0), ToDouble(BinaryFloatMath.Exp(F64, Bits(-745.0))));
        Assert.Equal(0.0, ToDouble(BinaryFloatMath.Exp(F64, Bits(-746.0))));
        Assert.Equal(double.PositiveInfinity, ToDouble(BinaryFloatMath.Cosh(F64, Bits(711.0))));
        AssertMatchesRuntimeOrWide("Cosh", 710.0, Math.Cosh(710.0), BinaryFloatMath.Cosh);
        Assert.Equal(double.NegativeInfinity, ToDouble(BinaryFloatMath.Sinh(F64, Bits(-711.0))));
        Assert.Equal(double.PositiveInfinity, ToDouble(BinaryFloatMath.Pow(F64, Bits(10.0), Bits(309.0))));
        Assert.Equal(1e308, ToDouble(BinaryFloatMath.Pow(F64, Bits(10.0), Bits(308.0))));
        Assert.Equal(0.0, ToDouble(BinaryFloatMath.Pow(F64, Bits(1.0000001), Bits(-1e300))));
        Assert.Equal(double.PositiveInfinity, ToDouble(BinaryFloatMath.Pow(F64, Bits(1.0000001), Bits(1e300))));
        Assert.Equal(double.PositiveInfinity, ToDouble(BinaryFloatMath.RadiansToDegrees(F64, Bits(double.MaxValue))));
        Assert.Equal(-1.0, ToDouble(BinaryFloatMath.ExpM1(F64, Bits(-100.0))));
        Assert.Equal(1.0, ToDouble(BinaryFloatMath.Tanh(F64, Bits(40.0))));
        AssertMatchesRuntimeOrWide("Tanh", 18.0, Math.Tanh(18.0), BinaryFloatMath.Tanh);

        // Exponents far outside binary64, at binary256: e^150000 ≈ 2^216404.3.
        BigInteger e = BinaryFloatMath.Exp(F256, F256.ConvertFrom(F64, Bits(150000.0), MidpointRounding.ToEven));
        Assert.True(F256.IsFinite(e));
        Assert.Equal(216404, F256.LogB(e));
        Assert.Equal(F256.PositiveInfinity, BinaryFloatMath.Exp(F256, F256.ConvertFrom(F64, Bits(190000.0), MidpointRounding.ToEven)));
    }

    [Fact]
    public void Tiny_arguments_keep_their_relative_precision()
    {
        BigInteger tiny = Bits(double.Epsilon);
        Assert.Equal(tiny, BinaryFloatMath.Sin(F64, tiny));
        Assert.Equal(tiny, BinaryFloatMath.ExpM1(F64, tiny));
        Assert.Equal(tiny, BinaryFloatMath.LogP1(F64, tiny));
        Assert.Equal(F64.One, BinaryFloatMath.Cos(F64, tiny));
        Assert.True(Ulps(1e-300 * Math.Log(2), ToDouble(BinaryFloatMath.Exp2M1(F64, Bits(1e-300)))) <= 1);
        Assert.True(Ulps(1e-300 / Math.PI, ToDouble(BinaryFloatMath.AtanPi(F64, Bits(1e-300)))) <= 1);
        Assert.True(Ulps(Math.PI * 1e-300, ToDouble(BinaryFloatMath.SinPi(F64, Bits(1e-300)))) <= 1);

        // binary256's smallest subnormal and a value far below binary64's range keep full relative precision.
        Assert.Equal(BigInteger.One, BinaryFloatMath.Sin(F256, BigInteger.One));
        BigInteger scaled = BinaryFloatMath.Exp2M1(F256, F256.ScaleB(F256.One, -200000, MidpointRounding.ToEven));
        Assert.True(F256.IsNormal(scaled));
        Assert.Equal(-200001, F256.LogB(scaled));
    }
}
