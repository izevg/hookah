<?php

declare(strict_types=1);

namespace Shop\Shipping;

#[\Attribute]
final readonly class ShippingQuote
{
    public function __construct(public int $grams, public string $zone) {}

    public function price(): int
    {
        return match ($this->zone) {
            'local' => 300 + intdiv($this->grams, 100),
            'regional' => 500 + intdiv($this->grams, 50),
            default => 900,
        };
    }
}
