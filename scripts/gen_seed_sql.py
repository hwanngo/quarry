#!/usr/bin/env python3
"""Turn the generated CSVs into one seed.sql per dataset.

Why SQL rather than `\\copy`: integration tests bring up Postgres with
testcontainers and run migrations plus a seed file through the normal sqlx
path. A `\\copy` needs a psql client and a readable file inside the container,
which CI would have to arrange; plain SQL just runs.

Column types are inferred from the data, so `sum(total_vnd)` works and dates
sort correctly instead of everything landing in text.

Usage: python3 scripts/gen_seed_sql.py [--datasets evals/datasets]
"""

import argparse
import csv
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DATASETS = ROOT / "evals" / "datasets"

INT_RE = re.compile(r"^-?\d+$")
NUM_RE = re.compile(r"^-?\d+\.\d+$")
DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
TS_RE = re.compile(r"^\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}(:\d{2})?")

# Columns that hold personal-ish data in the sample sets. The seed marks them
# so the sensitive-column path is exercised by integration tests, not only by
# unit tests with hand-made fixtures.
SENSITIVE = {"email", "phone"}

# Primary and foreign keys per dataset. The Postgres connector reads these back
# and puts them in the prompt, which is how the model knows what joins to what
# instead of guessing from column names.
KEYS = {
    "retail": {
        "pk": {"products": "product_id", "customers": "customer_id", "orders": "order_id"},
        "fk": [
            ("orders", "customer_id", "customers", "customer_id"),
            ("orders", "product_id", "products", "product_id"),
        ],
    },
    "clinic": {
        "pk": {
            "doctors": "doctor_id", "patients": "patient_id",
            "appointments": "appointment_id", "invoices": "invoice_id",
        },
        "fk": [
            ("appointments", "patient_id", "patients", "patient_id"),
            ("appointments", "doctor_id", "doctors", "doctor_id"),
            ("invoices", "appointment_id", "appointments", "appointment_id"),
        ],
    },
    "b2b": {
        "pk": {"dealers": "dealer_id", "skus": "sku_id", "receivables": "receivable_id"},
        "fk": [
            ("receivables", "dealer_id", "dealers", "dealer_id"),
            ("inventory", "sku_id", "skus", "sku_id"),
        ],
    },
}

TABLE_COMMENTS = {
    "orders": "One row per order line, including returns as negative quantities",
    "customers": "Retail and wholesale customers",
    "products": "Product catalogue with cost and list price in VND",
    "appointments": "Clinic appointments; status is completed, no_show or cancelled",
    "patients": "Pseudonymous patient records; no names are stored",
    "doctors": "Doctors and their consultation fee in VND",
    "invoices": "One invoice per completed appointment",
    "dealers": "B2B dealers with credit limit and tier",
    "receivables": "Dealer invoices with outstanding amount and days overdue",
    "inventory": "Stock on hand per SKU per warehouse",
    "skus": "SKU catalogue with list price in VND",
}


def infer(values):
    """Narrowest type every non-empty value fits."""
    seen = [v for v in values if v != ""]
    if not seen:
        return "text"
    if all(INT_RE.match(v) for v in seen):
        # Room for VND totals, which exceed int4.
        return "bigint"
    if all(INT_RE.match(v) or NUM_RE.match(v) for v in seen):
        return "numeric"
    if all(DATE_RE.match(v) for v in seen):
        return "date"
    if all(TS_RE.match(v) for v in seen):
        return "timestamp"
    return "text"


def lit(value, pg_type):
    if value == "":
        return "NULL"
    if pg_type in ("bigint", "numeric"):
        return value
    return "'" + value.replace("'", "''") + "'"


def table_sql(name, header, rows, keys):
    types = [infer([r[i] for r in rows]) for i in range(len(header))]
    out = [f"DROP TABLE IF EXISTS {name} CASCADE;", f"CREATE TABLE {name} ("]
    cols = [f'    "{h}" {t}' for h, t in zip(header, types)]
    out.append(",\n".join(cols))
    out.append(");")

    pk = keys.get("pk", {}).get(name)
    if pk and pk in header:
        out.append(f'ALTER TABLE {name} ADD PRIMARY KEY ("{pk}");')

    # Comments are what the agent reads as table and column descriptions, so
    # they are part of the fixture, not decoration.
    if name in TABLE_COMMENTS:
        out.append(
            f"COMMENT ON TABLE {name} IS '"
            + TABLE_COMMENTS[name].replace("'", "''")
            + "';"
        )
    for h in header:
        if h in SENSITIVE:
            out.append(
                f"COMMENT ON COLUMN {name}.\"{h}\" IS "
                f"'sensitive: values are masked in results';"
            )

    # Batched inserts: one statement per 500 rows keeps the file parseable by
    # a simple splitter without producing a 4000-value single statement.
    collist = ", ".join(f'"{h}"' for h in header)
    for start in range(0, len(rows), 500):
        chunk = rows[start:start + 500]
        out.append(f"INSERT INTO {name} ({collist}) VALUES")
        tuples = [
            "  (" + ", ".join(lit(v, t) for v, t in zip(row, types)) + ")"
            for row in chunk
        ]
        out.append(",\n".join(tuples) + ";")
    return "\n".join(out) + "\n\n", types


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    # So CI can regenerate into a scratch directory and diff against what is
    # committed, rather than overwriting the repository to check it.
    ap.add_argument("--datasets", default=DATASETS, type=Path)
    args = ap.parse_args()

    for dataset in sorted(p for p in args.datasets.iterdir() if p.is_dir()):
        keys = KEYS.get(dataset.name, {})
        parts = [
            f"-- Seed data for the `{dataset.name}` sample dataset.\n"
            "-- Generated by scripts/gen_seed_sql.py from the CSVs in this folder.\n"
            "-- Do not edit by hand; regenerate instead.\n\n"
        ]
        total = 0
        # Parents before children, so the foreign keys added at the end apply.
        for csv_path in sorted(dataset.glob("*.csv")):
            with csv_path.open(newline="", encoding="utf-8") as f:
                reader = csv.reader(f)
                header = next(reader)
                rows = list(reader)
            sql, _ = table_sql(csv_path.stem, header, rows, keys)
            parts.append(sql)
            total += len(rows)

        # Foreign keys last: the generated data has a few orphans by design
        # (dirty data is the point), so these are NOT VALID — the constraint is
        # recorded for the schema prompt without rejecting existing rows.
        for child, col, parent, pcol in keys.get("fk", []):
            parts.append(
                f'ALTER TABLE {child} ADD CONSTRAINT {child}_{col}_fkey '
                f'FOREIGN KEY ("{col}") REFERENCES {parent}("{pcol}") NOT VALID;\n'
            )
        parts.append("\n")
        target = dataset / "seed.sql"
        target.write_text("".join(parts), encoding="utf-8")
        size_kb = target.stat().st_size // 1024
        try:
            shown = target.relative_to(ROOT)
        except ValueError:
            # Regenerating into a scratch directory outside the repository.
            shown = target
        print(f"{shown}  ({total} rows, {size_kb} KiB)")


if __name__ == "__main__":
    main()
