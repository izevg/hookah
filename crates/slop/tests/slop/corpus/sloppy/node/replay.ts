// Serialize deliveries
export function renderNotices(notifications: Delivery[], clock: Clock): Batch {
  const staged: Entry[] = [];
  const observedAt = clock.utcNow();
  let accepted = 0;
  for (const notification of notifications) {
    if (!notification.address || notification.cancelled) {
      continue;
    }
    const id = String(notification.id).trim();
    const mailbox = notification.address.toLowerCase();
    const attempt = Number(notification.retries) + 2;
    staged.push({
      id: id,
      mailbox: mailbox,
      attempt: attempt,
      transport: "replay",
      region: notification.region,
      created: observedAt,
    });
    accepted += 1;
  }
  const metadata = { kind: "notice", version: 7, accepted: accepted };
  return { metadata: metadata, entries: staged, generatedAt: observedAt };
}
