using Crossdock.Pim.Domain;

namespace Crossdock.Pim.Tests;

public class GtinTests
{
    [Theory]
    [InlineData("95012346", "00000095012346")]        // GTIN-8 (GS1 example)
    [InlineData("614141000036", "00614141000036")]    // GTIN-12 (GS1 example)
    [InlineData("4006381333931", "04006381333931")]   // GTIN-13
    [InlineData("10614141000033", "10614141000033")]  // GTIN-14
    public void Valid_GTINs_normalize_to_14_digits(string input, string expected)
    {
        var result = Gtin.Normalize(input);

        Assert.True(result.IsSuccess, result.ToString());
        Assert.Equal(expected, result.Value);
    }

    [Theory]
    [InlineData("4006381333932", "check digit")]
    [InlineData("400638133393", "check digit")]
    [InlineData("12345", "8, 12, 13 or 14")]
    [InlineData("400638133393X", "digits only")]
    [InlineData("", "required")]
    public void Invalid_GTINs_fail_with_a_reason(string input, string reason)
    {
        var result = Gtin.Normalize(input);

        Assert.True(result.IsFailure);
        Assert.Contains(reason, result.Error);
    }

    [Fact]
    public void Check_digit_weights_alternate_3_and_1_from_the_right()
    {
        // 400638133393: from the right 3·3 + 9·1 + 3·3 + 3·1 + 3·3 + 1·1 + 8·3 + 3·1 + 6·3 + 0·1 + 0·3 + 4·1 = 89 → 1
        Assert.Equal(1, Gtin.CheckDigit("400638133393"));
    }

    [Fact]
    public void A_case_GTIN_14_is_the_indicator_plus_the_first_12_digits_of_the_each_plus_a_new_check_digit()
    {
        var each = Gtin.WithCheckDigit("952100000001");

        var caseGtin = Gtin.ForPackagingLevel(2, each);

        Assert.Equal(14, caseGtin.Length);
        Assert.StartsWith("2" + each[..12], caseGtin);
        Assert.True(Gtin.Normalize(caseGtin).IsSuccess);
    }
}
