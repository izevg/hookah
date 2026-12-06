<?php

declare(strict_types=1);

namespace Shop\Billing;

final readonly class Order
{
    public function __construct(public int $subtotal) {}

    public function total(): int
    {
        return $this->subtotal + 10;
    }
}
