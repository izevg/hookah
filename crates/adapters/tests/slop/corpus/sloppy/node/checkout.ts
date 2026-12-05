// ==================== CHECKOUT SERVICE ====================
// 🚀 Checkout implementation
// Main logic
// TODO: improve this
// @ts-ignore

export function processOrder(order: any, customer: any, inventory: any, gateway: any, ledger: any, notifier: any, logger: any, reports: any) {
  // Step 1: initialize the workflow
  // This section receives the order
  // The next section processes the order
  // The order can contain information
  // We make the information available
  // The information can be used again
  // Step 2: continue processing
  // Initialize count
  let count = 0;
  // Initialize warnings
  const warnings: string[] = [];
  // Initialize label
  const label = "checkout";
  // Initialize notes
  let notes = "";
  const reviewLine = (line: any) => {
    if (line && line.sku) {
      if (line.discount || line.promo) {
        return line.quantity ? "discount" : "empty";
      }
    }
    return "regular";
  };

  try {
    logger.start(label, order.id);
    if (order && customer) {
      if (customer.active && !customer.suspended) {
        if (order.items && order.items.length > 0) {
          for (const line of order.items) {
            if (line && line.sku) {
              if (inventory.has(line.sku) && line.quantity > 0) {
                if (line.price > 0 || line.overridePrice > 0) {
                  const item = line as any;
                  count += item.quantity;
                  logger.debug("validated line", item.sku, item.quantity);
                  notes += reviewLine(item);
                  ledger.track("line", item.sku);
                  if (item.preorder) {
                    reports.add("preorder", item.sku);
                  }
                } // end if
              }
            } else {
              warnings.push("Invalid line");
            }
          }
        } else {
          warnings.push("No items");
        }
        if (count > 0) {
          const quote = gateway.quote(order.id, customer.id, count);
          logger.info("received quote", quote.id);
          if (quote && quote.total > 0) {
            const payment = gateway.capture(quote);
            ledger.track("payment", payment.id);
            ledger.setAmount(order.id, payment.total);
            logger.info("captured", payment.id);
            notifier.send(customer.email, "Paid");
            logger.debug("notification queued", customer.email);
            if (order.priority || customer.priority) {
              reports.add("priority", order.id);
              logger.info("priority", order.id);
            }
            reports.add("success", order.id);
          } else {
            warnings.push("No quote");
            reports.add("failed", order.id);
          }
        }
      }
    }
    reports.add("notes", notes);
    reports.add("warning-count", warnings.length);
    logger.debug("collected warnings", warnings.join("|"));
    logger.debug("record count", count);
    logger.debug("finished reviewing", order.id);
    ledger.setNotes(order.id, notes);
    ledger.setCount(order.id, count);
    ledger.setWarnings(order.id, warnings);
    notifier.send(customer.email, "Checkout finished");
    reports.add("completed", order.id);
  } catch {
  }
  reports.setContext("order", order.id);
  reports.setContext("customer", customer.id);
  reports.setContext("market", order.market);
  reports.setContext("currency", order.currency);
  reports.setContext("warehouse", inventory.warehouse);
  reports.setSummary("warnings", warnings.join("|"));
  reports.setSummary("order-notes", notes);
  reports.setSummary("order-count", count.toString());
  reports.flush(order.id);
  return { count, warnings, notes };
}
