using System.Diagnostics.CodeAnalysis;

namespace Crossdock.Contracts;

/// <summary>
/// The outcome of an operation that can fail in an expected way: either a value or a typed error.
/// Expected failures are returned, not thrown.
/// </summary>
public sealed class Result<T, TError>
    where T : notnull
    where TError : notnull
{
    private readonly T? _value;
    private readonly TError? _error;

    private Result(T? value, TError? error, bool isSuccess)
    {
        _value = value;
        _error = error;
        IsSuccess = isSuccess;
    }

    [MemberNotNullWhen(true, nameof(_value))]
    [MemberNotNullWhen(false, nameof(_error))]
    public bool IsSuccess { get; }

    public bool IsFailure => !IsSuccess;

    /// <summary>The value. Throws if the result is a failure; check <see cref="IsSuccess"/> or use <see cref="Match{TOut}"/>.</summary>
    public T Value => IsSuccess ? _value : throw new InvalidOperationException($"The result is a failure: {_error}");

    /// <summary>The error. Throws if the result is a success.</summary>
    public TError Error => IsSuccess ? throw new InvalidOperationException("The result is a success.") : _error;

    public static Result<T, TError> Success(T value) => new(value ?? throw new ArgumentNullException(nameof(value)), default, true);

    public static Result<T, TError> Failure(TError error) => new(default, error ?? throw new ArgumentNullException(nameof(error)), false);

    public TOut Match<TOut>(Func<T, TOut> onSuccess, Func<TError, TOut> onFailure) =>
        IsSuccess ? onSuccess(_value) : onFailure(_error);

    public bool TryGetValue([NotNullWhen(true)] out T? value, [NotNullWhen(false)] out TError? error)
    {
        value = _value;
        error = _error;
        return IsSuccess;
    }

    public override string ToString() => IsSuccess ? $"Success({_value})" : $"Failure({_error})";
}
