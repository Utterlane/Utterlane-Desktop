"""Verify the complete local diagnostic report and its explicit sharing actions."""
import os
from pathlib import Path
import unittest

from playwright.sync_api import expect, sync_playwright


URL = os.getenv("MOCKUP_URL") or (Path(__file__).resolve().parents[1] / "docs/mockup-design/index.html").as_uri()


class DiagnosticsTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        runner = sync_playwright().start()
        cls.addClassCleanup(runner.stop)
        cls.browser = runner.chromium.launch(channel=os.getenv("PLAYWRIGHT_CHANNEL"), args=["--mute-audio"])
        cls.addClassCleanup(cls.browser.close)

    def setUp(self):
        self.page = self.browser.new_page(accept_downloads=True)
        self.addCleanup(self.page.close)
        self.page.add_init_script("""Object.defineProperty(navigator, 'clipboard', {value: {
          async writeText(text) { if (window.denyClipboard) throw new DOMException('private-reason','NotAllowedError');
            window.copied = text; }
        }});""")
        self.page.goto(URL, wait_until="commit")
        self.page.get_by_role("heading", name="Home", exact=True).wait_for()
        self.page.clock.install()
        self.page.clock.pause_at(self.page.evaluate("Date.now()+1000"))

    def open_logs(self):
        self.page.locator('.navitem[data-go="Settings"]').click()
        self.page.locator('[data-settings-section="Engine"]').click()
        self.open_button = self.page.get_by_role("button", name="View debug logs")
        expect(self.open_button).to_be_visible(timeout=1500)
        self.open_button.click()
        self.dialog = self.page.get_by_role("dialog", name="Application debug logs")
        return self.dialog.get_by_label("Session log", exact=True)

    def test_capture_import_and_export_match_view(self):
        self.page.locator('.navitem[data-go="Imports"]').click()
        self.page.get_by_role("button", name="Add sample file").click()
        self.page.keyboard.press("Control+Space")
        self.page.clock.run_for(1800)
        self.page.keyboard.press("Control+Space")
        self.page.clock.run_for(4100)
        view = self.open_logs()
        report = view.inner_text()
        for expected in ("CrispASR", "not connected", "[Capture]", "[Engine]", "[Imports]", "[History]", "Take 2", "Import 1"):
            self.assertIn(expected, report)
        for private in ("Orchard walk", "Let us meet", "The gravel gives way", "file://", "?key="):
            self.assertNotIn(private, report)
        self.dialog.get_by_role("button", name="Copy logs").click()
        self.assertEqual(self.page.evaluate("window.copied"), report)
        with self.page.expect_download() as download:
            self.dialog.get_by_role("button", name="Download logs").click()
        file = download.value
        self.assertTrue(file.suggested_filename.endswith(".txt"))
        self.assertEqual(Path(file.path()).read_text(encoding="utf8"), report)
        self.page.keyboard.press("Escape")
        expect(self.open_button).to_be_focused()

    def test_live_errors_and_copy_failure(self):
        view = self.open_logs()
        self.page.evaluate("""window.dispatchEvent(new ErrorEvent('error', {
          error: new TypeError('private-utterance'), filename: 'file:///secret/app.js?key=secret',
          lineno: 23, colno: 4, message: 'private-utterance'
        }))""")
        expect(view).to_contain_text("TypeError")
        expect(view).to_contain_text("app.js:23:4")
        self.assertNotIn("secret", view.inner_text())
        self.assertNotIn("private-utterance", view.inner_text())
        self.page.evaluate("window.denyClipboard = true")
        self.dialog.get_by_role("button", name="Copy logs").click()
        expect(self.dialog).to_contain_text("Clipboard unavailable")
        expect(self.dialog.get_by_role("button", name="Download logs")).to_be_enabled()


if __name__ == "__main__":
    unittest.main()
