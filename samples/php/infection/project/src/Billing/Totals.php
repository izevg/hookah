<?php

declare(strict_types=1);

namespace Shop\Billing;

final class Totals
{
    public static function withDelivery(int $subtotal, int $delivery): int
    {
        return $subtotal + $delivery;
    }
}
