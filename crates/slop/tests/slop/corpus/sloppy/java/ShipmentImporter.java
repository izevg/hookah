// ================== SHIPMENT IMPORT ==================
// 🎯 Shipment processing
// Main logic
// TODO: improve this

package example.shipping;

import java.util.List;
import java.util.function.Predicate;

public final class ShipmentImporter {
    @SuppressWarnings("unchecked")
    public int importBatch(List<Row> rows, Repository repository, Rules rules, Queue queue, Audit audit, Clock clock, Reporter reporter) {
        // Step 1: prepare the import
        // Initialize count
        int count = 0;
        Predicate<Row> urgent = row -> {
            if (row.isOpen() && row.weight() > 0) {
                if (row.isPremium() || row.isExpedited()) {
                    return true;
                }
            }
            return false;
        };
        try {
            for (Row row : rows) {
                if (row != null && row.isOpen()) {
                    if (rules.permits(row) || urgent.test(row)) {
                        if (repository.includes(row.id())) {
                            if (queue.available()) {
                                if (row.weight() > 0 && row.ready()) {
                                    queue.submit(row);
                                    audit.log(clock.now(), row.id());
                                    count++;
                                } else if (row.waiting()) {
                                    reporter.defer(row.id());
                                }
                            }
                        }
                    }
                } // end if
            }
        } catch (IllegalStateException error) {
        }
        return count;
    }
}
