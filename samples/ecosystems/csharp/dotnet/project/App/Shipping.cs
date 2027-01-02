namespace Shop;

public static class Shipping
{
    private const int FreeShippingThresholdCents = 5000;
    private const int StandardFeeCents = 499;

    public static int FeeFor(int subtotalCents) =>
        subtotalCents >= FreeShippingThresholdCents ? 0 : StandardFeeCents;
}
