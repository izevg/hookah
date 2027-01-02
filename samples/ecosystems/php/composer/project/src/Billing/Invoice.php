<?php

declare(strict_types=1);

namespace Shop\Billing;

final readonly class Invoice
{
    public function __construct(public int $subtotal, public int $delivery)
    {
        if ($subtotal < 0 || $delivery < 0) {
            throw new \InvalidArgumentException('Amounts must be non-negative.');
        }
    }

    public function total(): int
    {
        return $this->subtotal + $this->delivery;
    }
}
