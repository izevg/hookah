"""Cart pricing helpers."""


def discount(total: int) -> int:
    """Return a 10% discount when the total reaches 100 cents."""
    if total >= 100:
        return total // 10
    return 0


def payable(total: int) -> int:
    """Return what the customer pays, in cents."""
    return total - discount(total)
