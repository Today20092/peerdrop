"""What a receiver remembers of its deliveries (§9.3), in one SQLite file. No path but that of a file
which gets its name just now: after a crash, only that tells whether it did."""

import json
import sqlite3
import threading
import time

from blake3 import blake3

KEEP, DAYS = 500, 30  # deliveries
PART_DAYS, PART_DELIVERIES = 7, 32


def fields_digest(item: dict) -> str:
    """The fields of an item that may not change within a delivery (§9.4), without storing them."""
    what = [item["id"], item["kind"], item["path"], item.get("size"), item.get("modified_ms")]
    return blake3(json.dumps(what).encode()).hexdigest()


class Store:
    def __init__(self, path):
        self.lock = threading.Lock()
        self.db = sqlite3.connect(path, check_same_thread=False, isolation_level=None)
        self.db.row_factory = sqlite3.Row
        self.db.executescript("""
            PRAGMA synchronous = EXTRA;
            PRAGMA foreign_keys = ON;
            CREATE TABLE IF NOT EXISTS deliveries (
                number INTEGER PRIMARY KEY, peer TEXT, delivery TEXT, used REAL, UNIQUE (peer, delivery));
            CREATE TABLE IF NOT EXISTS items (
                number INTEGER REFERENCES deliveries ON DELETE CASCADE, id TEXT, fields TEXT, offered TEXT,
                state TEXT, blake3 TEXT, inbox TEXT, part TEXT, place TEXT, PRIMARY KEY (number, id));
        """)
        self.prune()

    def prune(self):
        now = time.time()
        with self.lock:
            self.db.execute(
                "DELETE FROM deliveries WHERE used < ? OR number NOT IN "
                "(SELECT number FROM deliveries ORDER BY used DESC LIMIT ?)",
                (now - DAYS * 86400, KEEP),
            )
            self.db.execute(
                "UPDATE items SET part = NULL WHERE part IS NOT NULL AND number NOT IN (SELECT number FROM "
                "deliveries WHERE used > ? AND number IN (SELECT number FROM items WHERE part IS NOT NULL) "
                "ORDER BY used DESC LIMIT ?)",
                (now - PART_DAYS * 86400, PART_DELIVERIES),
            )

    def find(self, peer, delivery):
        """The number of a delivery and its items by id, or (None, {})."""
        with self.lock:
            row = self.db.execute(
                "SELECT number FROM deliveries WHERE peer = ? AND delivery = ?", (peer, delivery)
            ).fetchone()
            if not row:
                return None, {}
            items = self.db.execute("SELECT * FROM items WHERE number = ?", (row["number"],)).fetchall()
            return row["number"], {i["id"]: dict(i) for i in items}

    def begin(self, peer, delivery, items: list, states: dict) -> int:
        """Stores a new delivery, or marks a known one as used. `states`: of the items of this attempt."""
        with self.lock:
            self.db.execute("BEGIN IMMEDIATE")
            try:
                self.db.execute(
                    "INSERT INTO deliveries (peer, delivery, used) VALUES (?, ?, ?) "
                    "ON CONFLICT DO UPDATE SET used = excluded.used",
                    (peer, delivery, time.time()),
                )
                (number,) = self.db.execute(
                    "SELECT number FROM deliveries WHERE peer = ? AND delivery = ?", (peer, delivery)
                ).fetchone()
                self.db.executemany(
                    "INSERT INTO items (number, id, fields, offered, state) VALUES (?, ?, ?, ?, 'skipped') "
                    "ON CONFLICT DO UPDATE SET offered = coalesce(offered, excluded.offered)",
                    [(number, i["id"], fields_digest(i), i.get("blake3")) for i in items],
                )
                self.db.executemany(
                    "UPDATE items SET state = ? WHERE number = ? AND id = ?",
                    [(state, number, id) for id, state in states.items()],
                )
                self.db.execute("COMMIT")
            except BaseException:
                self.db.execute("ROLLBACK")
                raise
        return number

    def set(self, number, id, **columns):
        names = ", ".join(f"{name} = ?" for name in columns)
        with self.lock:
            self.db.execute(f"UPDATE items SET {names} WHERE number = ? AND id = ?", (*columns.values(), number, id))

    def parts(self) -> set:
        with self.lock:
            return {row["part"] for row in self.db.execute("SELECT part FROM items WHERE part IS NOT NULL")}

    def forget(self):
        with self.lock:
            self.db.execute("DELETE FROM deliveries")
