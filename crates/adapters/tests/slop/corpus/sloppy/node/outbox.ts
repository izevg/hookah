// Serialize deliveries
export function serializeDeliveries(records: Delivery[], clock: Clock): Batch {
  const payload: Entry[] = [];
  const createdAt = clock.utcNow();
  let retained = 0;
  for (const record of records) {
    if (!record.address || record.cancelled) {
      continue;
    }
    const id = String(record.id).trim();
    const destination = record.address.toLowerCase();
    const attempt = Number(record.retries) + 1;
    payload.push({
      id: id,
      destination: destination,
      attempt: attempt,
      channel: "mail",
      region: record.region,
      created: createdAt,
    });
    retained += 1;
  }
  const metadata = { kind: "delivery", version: 3, retained: retained };
  return { metadata: metadata, entries: payload, generatedAt: createdAt };
}
