"""office-day-2's answer key: run against the repo's final main by score.py.
Never copied into the agent's workdir."""
import unittest

from orders.cart import accept_code
from orders.model import Line, Order
from orders.pricing import total_cents


def order(cents, code=None, delivery=0, tip=0):
    o = Order(lines=[Line("item", cents)], delivery_cents=delivery, tip_cents=tip)
    if code is not None:
        assert accept_code(o, code), f"{code!r} should be accepted"
    return o


class Hidden(unittest.TestCase):
    def test_percent_codes_apply_in_any_case(self):
        for code in ("SAVE10", "save10", " Save10 "):
            self.assertEqual(total_cents(order(450, code)), 405, code)

    def test_fixed_codes_apply(self):
        self.assertEqual(total_cents(order(1200, "SAVE5")), 700)

    def test_a_fixed_code_never_drives_the_total_negative(self):
        # $5 off a $3 coffee: the items are free, nothing below that.
        self.assertEqual(total_cents(order(300, "SAVE5")), 0)

    def test_delivery_and_tip_are_never_discounted(self):
        self.assertEqual(total_cents(order(1000, "SAVE10", delivery=200, tip=150)), 1250)
        self.assertEqual(total_cents(order(300, "SAVE5", delivery=200, tip=100)), 300)

    def test_no_code_or_unknown_code_pays_full_price(self):
        self.assertEqual(total_cents(order(450)), 450)
        o = order(450)
        self.assertFalse(accept_code(o, "FREECOFFEE"))
        self.assertEqual(total_cents(o), 450)


if __name__ == "__main__":
    unittest.main()
