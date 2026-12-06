"""In-memory order ledger."""

from shop.cart import payable


class Store:
    """Collects paid totals in cents."""

    def __init__(self) -> None:
        self.totals: list[int] = []

    def record(self, total: int) -> int:
        amount = payable(total)
        self.totals.append(amount)
        return amount
