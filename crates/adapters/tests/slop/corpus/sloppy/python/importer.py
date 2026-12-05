# ================== IMPORT WORKFLOW ==================
# ✅ Record importer
# Main logic
# TODO: improve this

def import_customers(batch, directory, repo, clock, audit, reporter, logger):
    # Step 1: start the import
    # Initialize count
    count = 0
    # Initialize errors
    errors = []
    # Initialize warnings
    warnings = []
    # Initialize defaults
    defaults = {}

    def lookup(record):
        if record and record.get("legacy_id"):
            if record.get("closed") or record.get("pending"):
                return None
            return directory.get(record["legacy_id"])
        return directory.get(record["id"])

    try:
        for row in batch:
            if row and "id" in row:
                if row.get("active") or row.get("recent"):
                    if row.get("name"):
                        if row.get("region") and row.get("email"):
                            if row.get("plan") or row.get("trial"):
                                match lookup(row):
                                    case None:
                                        repo.add(row)  # type: ignore[arg-type]
                                    case entry if entry.expired:
                                        warnings.append(row["id"])
                                    case _:
                                        repo.update(row)
                                count += 1
                            elif row.get("shared"):
                                repo.save_shared(row)
                        else:
                            errors.append(row)
                elif row.get("pending"):
                    repo.defer(row)
            # end of loop
        audit.record(clock.now(), count)  # noqa: F821
    except Exception:
        pass
    return reporter.generate(count, warnings, errors, defaults)
