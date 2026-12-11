using System.Data.Common;
using Crossdock.Infrastructure.CrossDb;

namespace Crossdock.Tests;

/// <summary>DB 11 (JAM-738): CrossDB error codes map to .NET exceptions by SQLSTATE class (design decision 4).</summary>
public class CrossDbExceptionTests
{
    public static TheoryData<string> Codes
    {
        get
        {
            var data = new TheoryData<string>();
            foreach (var name in CrossDbCodes.All.Keys)
            {
                data.Add(name);
            }

            return data;
        }
    }

    [Theory]
    [MemberData(nameof(Codes))]
    public void Every_code_creates_an_exception_carrying_its_name_SQLSTATE_and_transient_flag(string name)
    {
        var code = CrossDbCodes.All[name];

        var ex = CrossDbException.Create(name, "message", traceId: "0af7651916cd43dd8448eb211c80319c");

        Assert.IsAssignableFrom<DbException>(ex);
        Assert.Equal(name, ex.Code);
        Assert.Equal(code.SqlState, ex.SqlState);
        Assert.Equal(code.IsTransient, ex.IsTransient);
        Assert.Equal("0af7651916cd43dd8448eb211c80319c", ex.TraceId);
        Assert.Equal("message", ex.Message);
        Assert.NotEqual(typeof(CrossDbException), ex.GetType());
    }

    [Theory]
    [InlineData(CrossDbCodes.UniqueViolation, typeof(CrossDbIntegrityException), "23505", false)]
    [InlineData(CrossDbCodes.NotNullViolation, typeof(CrossDbIntegrityException), "23502", false)]
    [InlineData(CrossDbCodes.SerializationFailure, typeof(CrossDbSerializationException), "40001", true)]
    [InlineData(CrossDbCodes.Deadlock, typeof(CrossDbSerializationException), "40P01", true)]
    [InlineData(CrossDbCodes.PageChecksumMismatch, typeof(CrossDbInternalException), "XX001", false)]
    [InlineData(CrossDbCodes.FeatureNotSupported, typeof(CrossDbFeatureNotSupportedException), "0A000", false)]
    [InlineData(CrossDbCodes.DirectoryInUse, typeof(CrossDbObjectStateException), "55006", false)]
    [InlineData(CrossDbCodes.WalHoldLimitReached, typeof(CrossDbProgramLimitException), "54000", false)]
    [InlineData(CrossDbCodes.WriterBusy, typeof(CrossDbObjectStateException), "55P03", true)]
    [InlineData(CrossDbCodes.SnapshotTooOld, typeof(CrossDbSnapshotException), "72000", true)]
    public void The_SQLSTATE_class_picks_the_exception_type(string name, Type expected, string sqlState, bool transient)
    {
        var ex = CrossDbException.Create(name, "m");

        Assert.IsType(expected, ex);
        Assert.Equal(sqlState, ex.SqlState);
        Assert.Equal(transient, ex.IsTransient);
    }

    [Fact]
    public void An_unknown_code_from_a_newer_engine_becomes_an_internal_error_and_keeps_the_name()
    {
        var inner = new InvalidOperationException("inner");

        var ex = CrossDbException.Create("SomethingNewer", "it broke", inner: inner);

        Assert.IsType<CrossDbInternalException>(ex);
        Assert.Equal(CrossDbCodes.InternalError, ex.Code);
        Assert.Equal("XX000", ex.SqlState);
        Assert.Contains("SomethingNewer", ex.Message);
        Assert.Same(inner, ex.InnerException);
    }

    [Fact]
    public void Every_code_has_a_PascalCase_name_a_five_character_SQLSTATE_and_a_one_sentence_meaning()
    {
        Assert.NotEmpty(CrossDbCodes.All);
        foreach (var (name, code) in CrossDbCodes.All)
        {
            Assert.Equal(name, code.Name);
            Assert.True(char.IsAsciiLetterUpper(name[0]) && name.All(char.IsAsciiLetterOrDigit), name);
            Assert.Equal(5, code.SqlState.Length);
            Assert.EndsWith(".", code.Meaning);
        }
    }
}
