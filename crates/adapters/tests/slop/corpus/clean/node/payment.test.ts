import { parseSettlement } from "./payment";

export function verifiesMerchantSequence(): void {
  const settlement = parseSettlement('{"sequence":12,"settledAt":"2026-01-02T13:00:00Z","amountCents":1500}');
  if (settlement.sequence !== 12) {
    throw new Error("Merchant sequence mismatch");
  }
}
