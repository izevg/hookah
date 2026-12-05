from events import Event, is_contiguous


def test_accepts_initial_delivery():
    assert is_contiguous(Event("ledger-1", None), None)


def test_does_not_skip_missing_events():
    assert not is_contiguous(Event("ledger-3", "ledger-2"), "ledger-1")
