/*
 * Copyright 2026 Example Transport
 * SPDX-License-Identifier: Apache-2.0
 */

package example.transport;

import java.time.Instant;
import java.util.Objects;

/** A delivery receipt with the offset assigned by the broker. */
public final class Acknowledgement {
    private final long offset;
    private final Instant receivedAt;

    public Acknowledgement(long offset, Instant receivedAt) {
        if (offset < 0) {
            throw new IllegalArgumentException("Offset must be nonnegative");
        }
        this.offset = offset;
        this.receivedAt = Objects.requireNonNull(receivedAt);
    }

    public boolean confirms(long deliveryOffset) {
        // A receipt is scoped to a single offset because retries can arrive out of order.
        return offset == deliveryOffset;
    }

    public Instant receivedAt() {
        return receivedAt;
    }
}
