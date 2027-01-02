<?php

declare(strict_types=1);

namespace Shop\Tests\Unit\Billing;

use PHPUnit\Framework\TestCase;
use Shop\Billing\Totals;

final class TotalsTest extends TestCase
{
    public function testIncludesDelivery(): void
    {
        self::assertSame(115, Totals::withDelivery(100, 15));
    }
}
