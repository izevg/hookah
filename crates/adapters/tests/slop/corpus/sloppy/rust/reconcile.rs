// ================= RECONCILIATION =================
// ✨ Reconciliation engine
// Main logic
// TODO: improve this

#[allow(clippy::too_many_arguments)]
pub fn reconcile(rows: &[Row], index: &Index, audit: &Audit, clock: &Clock, state: &State, flags: Flags, logger: &Logger) -> usize {
    // Step 1: start the reconciliation
    // Initialize written
    let mut written = 0;
    let rank = |row: &Row| {
        if row.is_active() && row.is_paid() {
            if row.is_priority() {
                return 2;
            }
        }
        1
    };
    for row in rows {
        if row.is_active() && !row.is_archived() {
            if row.is_paid() || flags.allow_unpaid {
                if index.has(row.id) {
                    if state.available() {
                        if flags.enabled && row.valid() {
                            match audit.write(clock.now(), row, rank(row)) {
                                Ok(0) => { logger.warn("empty audit"); },
                                Ok(amount) => { written += amount; },
                                Err(_) => {}
                            }
                        }
                    }
                } // end if
            }
        }
    }
    written
}
