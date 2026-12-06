using Crossdock.Contracts;

namespace Crossdock.Tests;

public class ResultTests
{
    [Fact]
    public void A_success_holds_its_value()
    {
        var result = Result<int, string>.Success(42);

        Assert.True(result.IsSuccess);
        Assert.Equal(42, result.Value);
        Assert.Equal("ok 42", result.Match(v => $"ok {v}", e => e));
        Assert.Throws<InvalidOperationException>(() => result.Error);
    }

    [Fact]
    public void A_failure_holds_its_error()
    {
        var result = Result<int, string>.Failure("nope");

        Assert.True(result.IsFailure);
        Assert.Equal("nope", result.Error);
        Assert.False(result.TryGetValue(out _, out var error));
        Assert.Equal("nope", error);
        Assert.Throws<InvalidOperationException>(() => result.Value);
    }

    [Fact]
    public void Null_values_and_errors_are_rejected()
    {
        Assert.Throws<ArgumentNullException>(() => Result<string, string>.Success(null!));
        Assert.Throws<ArgumentNullException>(() => Result<string, string>.Failure(null!));
    }
}
