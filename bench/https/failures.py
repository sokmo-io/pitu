"""Older load runs included connection failures in failed."""


def connection_errors(row):
    return sum(row.get("connection_errors", {}).values())


def failures(rows, label="failed {}"):
    failed = errors = 0
    formats = set()
    separate = False
    for row in rows:
        failed += row["failed"]
        errors += connection_errors(row)
        formats.add("sent" in row)
        separate |= "connection_errors" in row
    line = label.format(failed)
    if separate:
        line += f"  connection_errors {errors}"
    if len(formats) > 1:
        line += "  (mixed rows with and without sent, older failures include connection errors)"
    return line
