import os
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))

from core import i18n  # noqa: E402


class ActiveLanguageOnlyTest(unittest.TestCase):
    def setUp(self):
        self.saved = (i18n._language, i18n._messages, i18n._english)

    def tearDown(self):
        i18n._language, i18n._messages, i18n._english = self.saved

    def test_a_key_the_active_language_has_does_not_read_english(self):
        i18n.set_language("ko")
        i18n._english = None
        loaded = []
        real = i18n._load
        with mock.patch.object(i18n, "_load", side_effect=lambda lang: loaded.append(lang) or real(lang)):
            text = i18n.t("help.enter")
        self.assertIn("보내기", text)
        self.assertEqual(loaded, [], "the key is in ko: no other language file is read")
        self.assertIsNone(i18n._english)

    def test_a_key_missing_in_the_active_language_comes_from_english(self):
        i18n.set_language("ko")
        i18n._messages = {}  # simulate a missing key in the active language
        self.assertEqual(i18n.t("help.enter"), i18n._load("en")["help.enter"])

    def test_an_unknown_key_is_shown_as_the_key(self):
        i18n.set_language("en")
        self.assertEqual(i18n.t("no.such.key"), "no.such.key")


class LocaleFilesTest(unittest.TestCase):
    """Every language file has the English keys, no key twice, and no English text copied as a translation."""

    ALLOWED_ENGLISH = {"mode.local", "mode.supabase"}  # mode names stay English on purpose

    def load_pairs(self, language):
        import json

        def keep(pairs):
            seen = []
            for key, _ in pairs:
                self.assertNotIn(key, seen, f"{language}: {key} appears twice")
                seen.append(key)
            return dict(pairs)

        path = i18n.LOCALES_DIR / f"{language}.json"
        return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=keep)

    def test_every_language_has_the_english_keys_and_no_key_twice(self):
        english = self.load_pairs("en")
        for language in i18n.SUPPORTED:
            self.assertEqual(set(self.load_pairs(language)), set(english), language)

    def test_no_translation_is_the_english_text_copied(self):
        english = self.load_pairs("en")
        for language in i18n.SUPPORTED[1:]:
            for key, value in self.load_pairs(language).items():
                if key in self.ALLOWED_ENGLISH or "[" in value:
                    continue
                self.assertNotEqual(value, english[key], f"{language}: {key} is the English text copied")


if __name__ == "__main__":
    unittest.main()
