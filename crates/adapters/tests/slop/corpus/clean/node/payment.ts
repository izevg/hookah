// Copyright 2026 Example Payments
// SPDX-License-Identifier: Apache-2.0

interface SettlementEvent {
  sequence: number;
  settledAt: string;
  amountCents: number;
}

/** The processor delivers events in sequence order within a merchant stream. */
export function parseSettlement(raw: string): SettlementEvent {
  const payload: unknown = JSON.parse(raw);
  if (typeof payload !== "object" || payload === null) {
    throw new Error("Expected a settlement object");
  }
  const event = payload as Partial<SettlementEvent>;
  if (event.sequence === undefined || event.settledAt === undefined || event.amountCents === undefined) {
    throw new Error("Missing settlement fields");
  }

  // Keep the processor's text timestamp so replay preserves its original UTC offset.
  return { sequence: event.sequence, settledAt: event.settledAt, amountCents: event.amountCents };
}
