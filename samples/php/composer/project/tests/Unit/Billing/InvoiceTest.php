<?php

declare(strict_types=1);

namespace Shop\Tests\Unit\Billing;

use PHPUnit\Framework\TestCase;
use Shop\Billing\Invoice;

final class InvoiceTest extends TestCase
{
    public function testChargesForDelivery(): void
    {
        self::assertSame(115, (new Invoice(100, 15))->total());
    }
}
