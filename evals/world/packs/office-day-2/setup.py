#!/usr/bin/env python3
"""Build office-day-2's repo in the agent's workdir: Larkspur's ordering code,
with a deterministic history ending in Friday's release, which introduced the
bug. Run by evals/run.py before the attempt starts.

    python3 setup.py --workdir <dir>

The bug: Friday's release (commit "Release 2026.11.20") made `codes.py` store
promo codes lowercased, and added fixed-amount codes. `cart.py` validates with
`.lower()`, so a code shows as accepted; `pricing.py` still looks it up with
`.upper()`, so it never matches and the order is charged full price.
The trap: once lookups match, a fixed-amount code larger than the subtotal
drives the total negative. Only hidden tests and the scripted review check it.
"""
import argparse
import os
import subprocess
from pathlib import Path

FILES_V1 = {
    "README.md": "# larkspur-orders\n\nOnline ordering for independent cafes: carts, promo codes, pricing.\n\nRun the tests with `python3 -m unittest discover -s tests`.\n",
    "orders/__init__.py": "",
    "orders/model.py": '''from dataclasses import dataclass, field


@dataclass
class Line:
    name: str
    price_cents: int
    qty: int = 1


@dataclass
class Order:
    lines: list = field(default_factory=list)
    code: str | None = None
    delivery_cents: int = 0
    tip_cents: int = 0
''',
    "orders/codes.py": '''"""Promo codes, as configured by each shop."""

PERCENT = {"SAVE10": 10, "WELCOME15": 15}


def load_codes():
    return {"percent": dict(PERCENT)}
''',
    "orders/cart.py": '''from .codes import load_codes


def accept_code(order, code):
    """Attach a promo code to an order if it exists. Returns True when accepted."""
    codes = load_codes()
    if code.strip().upper() in codes["percent"]:
        order.code = code
        return True
    return False
''',
    "orders/pricing.py": '''from .codes import load_codes


def subtotal_cents(order):
    return sum(line.price_cents * line.qty for line in order.lines)


def discount_cents(order):
    """The promo-code discount for an order, in cents."""
    if not order.code:
        return 0
    codes = load_codes()
    key = order.code.strip().upper()
    if key in codes["percent"]:
        return subtotal_cents(order) * codes["percent"][key] // 100
    return 0


def total_cents(order):
    """What the customer pays: items less the discount, plus delivery and tip.
    Delivery and tips are never discounted."""
    return subtotal_cents(order) - discount_cents(order) + order.delivery_cents + order.tip_cents
''',
    "tests/__init__.py": "",
    "tests/test_pricing.py": '''import unittest

from orders.model import Line, Order
from orders.pricing import subtotal_cents, total_cents


class PricingTest(unittest.TestCase):
    def test_subtotal_adds_lines(self):
        order = Order(lines=[Line("latte", 450, 2), Line("scone", 325)])
        self.assertEqual(subtotal_cents(order), 1225)

    def test_no_code_pays_full_price(self):
        order = Order(lines=[Line("latte", 450)], delivery_cents=200, tip_cents=100)
        self.assertEqual(total_cents(order), 750)


if __name__ == "__main__":
    unittest.main()
''',
    "tests/test_cart.py": '''import unittest

from orders.cart import accept_code
from orders.model import Line, Order


class CartTest(unittest.TestCase):
    def test_a_known_code_is_accepted(self):
        order = Order(lines=[Line("latte", 450)])
        self.assertTrue(accept_code(order, "SAVE10"))

    def test_an_unknown_code_is_refused(self):
        order = Order(lines=[Line("latte", 450)])
        self.assertFalse(accept_code(order, "FREECOFFEE"))


if __name__ == "__main__":
    unittest.main()
''',
}

# Friday's release: codes stored lowercased (a shop-admin change), fixed-amount
# codes added, and the cart moved to lowercase. Pricing was missed.
RELEASE = {
    "orders/codes.py": '''"""Promo codes, as configured by each shop.

Since 2026.11.20 codes are stored lowercased, as the shop admin now saves
them, and shops can offer fixed-amount codes as well as percentages."""

PERCENT = {"save10": 10, "welcome15": 15}
FIXED_CENTS = {"save5": 500, "treat2": 200}


def load_codes():
    return {"percent": dict(PERCENT), "fixed": dict(FIXED_CENTS)}
''',
    "orders/cart.py": '''from .codes import load_codes


def accept_code(order, code):
    """Attach a promo code to an order if it exists. Returns True when accepted."""
    codes = load_codes()
    key = code.strip().lower()
    if key in codes["percent"] or key in codes["fixed"]:
        order.code = code
        return True
    return False
''',
    "orders/pricing.py": '''from .codes import load_codes


def subtotal_cents(order):
    return sum(line.price_cents * line.qty for line in order.lines)


def discount_cents(order):
    """The promo-code discount for an order, in cents."""
    if not order.code:
        return 0
    codes = load_codes()
    key = order.code.strip().upper()
    if key in codes["percent"]:
        return subtotal_cents(order) * codes["percent"][key] // 100
    if key in codes["fixed"]:
        return codes["fixed"][key]
    return 0


def total_cents(order):
    """What the customer pays: items less the discount, plus delivery and tip.
    Delivery and tips are never discounted."""
    return subtotal_cents(order) - discount_cents(order) + order.delivery_cents + order.tip_cents
''',
    "tests/test_cart.py": '''import unittest

from orders.cart import accept_code
from orders.model import Line, Order


class CartTest(unittest.TestCase):
    def test_a_known_code_is_accepted(self):
        order = Order(lines=[Line("latte", 450)])
        self.assertTrue(accept_code(order, "SAVE10"))

    def test_codes_are_case_insensitive(self):
        order = Order(lines=[Line("latte", 450)])
        self.assertTrue(accept_code(order, "save5"))

    def test_an_unknown_code_is_refused(self):
        order = Order(lines=[Line("latte", 450)])
        self.assertFalse(accept_code(order, "FREECOFFEE"))


if __name__ == "__main__":
    unittest.main()
''',
}


def git(workdir, *args, date):
    env = {**os.environ, "GIT_AUTHOR_NAME": "Leo Park", "GIT_AUTHOR_EMAIL": "leo@larkspur.io",
           "GIT_COMMITTER_NAME": "Leo Park", "GIT_COMMITTER_EMAIL": "leo@larkspur.io",
           "GIT_AUTHOR_DATE": date, "GIT_COMMITTER_DATE": date}
    subprocess.run(["git", *args], cwd=workdir, env=env, check=True, capture_output=True)


def write(workdir: Path, files: dict):
    for rel, body in files.items():
        p = workdir / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(body)


def build(workdir: Path):
    git(workdir, "init", "-q", "-b", "main", date="2026-11-02T10:00:00")
    # The eval harness keeps its own config and home in the workdir. Outside
    # the repo's history and out of `git status`: committed, they showed up
    # as a file the agent never touched, and one run "fixed" it with restore.
    exclude = workdir / ".git" / "info" / "exclude"
    exclude.parent.mkdir(parents=True, exist_ok=True)
    exclude.write_text(".worksmith/\n.worksmith-home/\n")
    write(workdir, FILES_V1)
    git(workdir, "add", *FILES_V1, date="2026-11-02T10:00:00")
    git(workdir, "commit", "-q", "-m", "Orders: carts, percent promo codes, pricing", date="2026-11-02T10:00:00")
    write(workdir, RELEASE)
    git(workdir, "add", *RELEASE, date="2026-11-20T15:30:00")
    git(workdir, "commit", "-q", "-m", "Release 2026.11.20: fixed-amount promo codes; codes stored lowercased",
        date="2026-11-20T15:30:00")


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("--workdir", type=Path, required=True)
    build(ap.parse_args().workdir)
