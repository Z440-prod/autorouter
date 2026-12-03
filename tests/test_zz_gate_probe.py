import unittest


class Probe(unittest.TestCase):
    def test_deliberate_failure(self):
        self.fail("controlled test of the release gate; never merge")
