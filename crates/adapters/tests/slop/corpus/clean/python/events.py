# Copyright 2026 Example Billing
# SPDX-License-Identifier: MIT

"""Decode envelopes from the billing event stream."""

from dataclasses import dataclass


@dataclass(frozen=True)
class Event:
    """An envelope after the broker's validation step."""

    event_id: str
    previous_id: str | None


def is_contiguous(event: Event, offset: str | None) -> bool:
    """Tell the consumer whether the event can advance its persisted offset."""
    if event.previous_id is None:
        # Older producers omit the previous ID during the first delivery.
        return offset is None
    return event.previous_id == offset


def partition_key(event: Event) -> str:
    # Redeliveries must stay on the same partition for broker-side deduplication.
    return event.event_id.partition("-")[0]
