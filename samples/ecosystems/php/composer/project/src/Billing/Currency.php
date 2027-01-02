<?php

declare(strict_types=1);

namespace Shop\Billing;

enum Currency: string
{
    case Euro = 'EUR';
    case Dollar = 'USD';
}
