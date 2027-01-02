using Xunit;

namespace Shop.Tests;

public sealed class ShippingTests
{
    [Fact]
    public void ChargesTheStandardFeeBelowTheThreshold()
    {
        var fee = Shipping.FeeFor(4999);

        Assert.Equal(499, fee);
    }
}
