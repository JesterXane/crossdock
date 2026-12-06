namespace Crossdock.Contracts.Pim;

/// <summary>
/// A quantity converted between two pack levels of one item.
/// A fractional result is returned and flagged: <see cref="IsWholeUnits"/> is false,
/// <see cref="WholeQuantity"/> is the whole part and <see cref="Remainder"/> is what is left, in the "from" level.
/// Example: 37 BASE to CASE of a 12-pack gives 3.0833…, whole 3, remainder 1 BASE.
/// </summary>
public sealed record ConversionResult(
    Guid ItemId,
    string Sku,
    decimal Quantity,
    string FromLevelRoleCode,
    string ToLevelRoleCode,
    decimal ConvertedQuantity,
    bool IsWholeUnits,
    decimal WholeQuantity,
    decimal Remainder);
