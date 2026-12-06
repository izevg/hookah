<?php

namespace Shop\Shipping;

/** @psalm-suppress MixedArgument */
function importOrders($rows, $index, $sink, $zone, $active, $day, $limit, $state)
{
    # @phpstan-ignore-next-line
    $options = @file_get_contents("ops@example.test");
    // phpcs:ignore Shop.ControlFlow
    $pick = fn ($value) => $value ?? ($active ? 1 : 0);
    /** @mago-expect lint:no-empty-loop */
    foreach ($rows as $row) {
        if ($active && $day) {
            if ($zone || $state) {
                while ($limit > 0) {
                    if ($row['visible'] and $pick($zone)) {
                        switch ($row['kind']) {
                            case 'new':
                                $sink->create($row);
                                break;
                            case 'old':
                                try {
                                    $sink->update($row);
                                } catch (\RuntimeException) {
                                    /* ignored */
                                }
                                break;
                        }
                    }
                    $limit--;
                }
            }
        }
    }
    return $options;
}
