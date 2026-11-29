"""Check the two transcript picker entry points in the offline browser mockup."""
import os
import unittest
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


URL = (Path(__file__).resolve().parents[1] / "docs/mockup-design/index.html").as_uri()
GARDEN = (
    "The garden sounds different before the gates open. Put the first listening bench beside the birches, "
    "where the leaves move even on a still morning.\n\n"
    "For the next walk: bring a small map and leave room for people to mark what they hear."
)


class HistoryPickerTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.driver = sync_playwright().start()
        cls.addClassCleanup(cls.driver.stop)
        cls.browser = cls.driver.chromium.launch(channel=os.getenv("PLAYWRIGHT_CHANNEL"))
        cls.addClassCleanup(cls.browser.close)

    def setUp(self):
        self.page = self.browser.new_page(viewport={"width": 1100, "height": 760}, color_scheme=os.getenv("MOCKUP_THEME", "light"))
        self.addCleanup(self.page.close)
        self.errors = []
        self.page.on("pageerror", lambda error: self.errors.append(str(error)))
        self.page.goto(URL)
        self.dialog = self.page.get_by_role("dialog", name="Recent transcripts", exact=True)
        self.search = self.dialog.get_by_role("searchbox", name="Search transcripts")
        self.older = self.dialog.get_by_role("button", name="Older matching transcripts")

    def tearDown(self):
        self.assertEqual(self.errors, [])

    def hotkey(self):
        self.page.keyboard.press("Alt+Shift+v")
        expect(self.search).to_be_focused()

    def assert_in_view(self):
        self.assertTrue(self.dialog.evaluate("""dialog => {
            const box = dialog.getBoundingClientRect();
            return box.left >= 0 && box.top >= 0 && box.right <= document.documentElement.clientWidth
                && box.bottom <= innerHeight && dialog.scrollWidth <= dialog.clientWidth;
        }"""))

    def test_hud_search_copies_original_multiline_and_restores_focus(self):
        self.page.clock.install()
        hud = self.page.get_by_role("region", name="Floating recording controls")
        self.page.get_by_role("button", name="Show HUD", exact=True).click()
        opener = hud.get_by_role("button", name="Recent transcripts")
        opener.click()
        expect(self.search).to_be_focused()
        self.search.fill("  MORNING. for the next walk ")
        row = self.dialog.get_by_role("button", name="The garden sounds different", exact=False)
        expect(row).to_have_count(1)
        self.assertNotIn("\n", row.inner_text())
        self.assertTrue(row.evaluate("r => r.scrollWidth > r.clientWidth && getComputedStyle(r).textOverflow === 'ellipsis'"))
        self.search.press("ArrowDown")
        expect(row).to_be_focused()
        row.press("Enter")
        result = self.page.get_by_role("dialog", name="Demo clipboard")
        self.assertEqual(result.locator("#modal-content p").inner_text(), GARDEN)
        self.page.mouse.move(0, 0)
        self.page.clock.fast_forward(2000)
        self.page.keyboard.press("Escape")
        expect(opener).to_be_focused()

    def test_pointer_origin_edge_clamp_resize_and_full_insert(self):
        opener = self.page.get_by_role("button", name="Toggle sidebar")
        opener.focus()
        self.page.mouse.move(103, 138)
        self.hotkey()
        box = self.dialog.bounding_box()
        self.assertAlmostEqual(box["x"], 103, delta=8)
        self.assertAlmostEqual(box["y"], 138, delta=8)
        self.page.keyboard.press("Escape")
        expect(opener).to_be_focused()
        self.page.mouse.move(1097, 758)
        self.hotkey()
        self.assert_in_view()
        self.page.set_viewport_size({"width": 320, "height": 330})
        self.page.wait_for_function("document.querySelector('#modal').getBoundingClientRect().right <= 320")
        self.assert_in_view()
        self.search.fill("mark what they hear")
        self.search.press("ArrowDown")
        self.page.keyboard.press("Enter")
        result = self.page.get_by_role("dialog", name="Inserted into demo editor")
        self.assertEqual(result.locator("#modal-content p").inner_text(), GARDEN)
        expect(result.get_by_role("button", name="Close dialog")).to_be_focused()

    def test_keyboard_only_fallback_and_older_filtered_results(self):
        self.page.clock.install()
        self.page.goto(URL + "#Imports")
        folder = self.page.get_by_role("button", name="Add sample folder")
        for _ in range(3):
            folder.press("Enter")
        self.page.clock.fast_forward(6500)
        self.page.wait_for_function("studio.pending === 0")
        folder.focus()
        self.hotkey()
        self.assert_in_view()
        last = self.dialog.get_by_role("button", name="I have added the revised map", exact=False)
        self.search.fill("west entrance needs a clearer label")
        expect(last).to_be_in_viewport(ratio=1)
        expect(self.older).to_be_hidden()
        self.search.fill("the")
        expect(self.older).to_be_visible()
        expect(last).not_to_be_in_viewport()
        for _ in range(12):
            if not self.older.is_visible():
                break
            self.older.press("Enter")
        expect(last).to_be_in_viewport(ratio=1)
        expect(self.older).to_be_hidden()
        expect(self.search).to_have_value("the")
        self.search.fill("not a retained transcript")
        expect(self.dialog).to_contain_text("No matching transcripts")
        expect(self.older).to_be_hidden()
        self.page.keyboard.press("Escape")
        expect(folder).to_be_focused()


if __name__ == "__main__":
    unittest.main(verbosity=2)
