"""Exercise Settings as a modal over the offline workspace and the simulated tray."""
import os
import unittest
from pathlib import Path
from urllib.parse import quote

from playwright.sync_api import expect, sync_playwright


URL = os.getenv("MOCKUP_URL") or (Path(__file__).resolve().parents[1] / "docs/mockup-design/index.html").as_uri()


class SettingsTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        driver = sync_playwright().start()
        cls.addClassCleanup(driver.stop)
        cls.browser = driver.chromium.launch(channel=os.getenv("PLAYWRIGHT_CHANNEL"), args=["--mute-audio"])
        cls.addClassCleanup(cls.browser.close)

    def setUp(self):
        self.page = self.browser.new_page(reduced_motion="reduce", viewport={"width": 1280, "height": 800})
        self.addCleanup(self.page.close)
        self.errors = []
        self.page.on("pageerror", lambda error: self.errors.append(str(error)))
        self.page.goto(URL, wait_until="commit")
        self.page.get_by_role("main").get_by_role("heading", name="Home", exact=True).wait_for()
        # The companion's sign-in link redirects to its clean workspace URL before deep links are available.
        self.workspace_url = self.page.url.split("#", 1)[0]
        self.settings = self.page.get_by_role("dialog", name="Settings", exact=True)
        self.entry = self.page.locator(".navitem[data-go=Settings]")

    def tearDown(self):
        self.assertEqual(self.errors, [])

    def section(self, name):
        return self.settings.locator(f'[data-settings-section="{name}"]')

    def test_statistics_settings_and_nested_import(self):
        self.page.get_by_role("button", name="Statistics", exact=True).click()
        expect(self.page.get_by_role("main").get_by_role("heading", name="Statistics", exact=True)).to_be_visible()
        expect(self.page.get_by_role("heading", name="Activity by date")).to_be_visible()
        self.entry.click()
        expect(self.section("General")).to_be_focused()
        self.section("Hotkeys").click()
        expect(self.settings.get_by_label("Ctrl+Space", exact=True)).to_be_visible()
        self.section("Floating controls").click()
        expect(self.settings.get_by_label("HUD scale")).to_be_visible()
        self.section("Models").click()
        expect(self.settings.get_by_role("region")).to_be_focused()
        self.settings.get_by_label("Recognition language").select_option("French")
        self.settings.get_by_label("Unload the model").select_option(label="5 minutes")
        self.settings.get_by_role("button", name="Use this model").click()
        import_info = self.settings.get_by_role("button", name="Preview local import")
        import_info.click()
        info = self.page.get_by_role("dialog", name="Local model import preview")
        expect(info).to_be_visible()
        self.page.keyboard.press("Escape")
        expect(import_info).to_be_focused()
        self.page.keyboard.press("Escape")
        expect(self.settings).to_be_hidden()
        expect(self.entry).to_be_focused()
        expect(self.page.locator("#crumb")).to_have_text("Statistics")

    def test_hotkeys_rebind_immediately_and_survive_reload(self):
        self.entry.click()
        hotkeys = self.section("Hotkeys")
        expect(hotkeys).to_be_visible(timeout=1500)
        hotkeys.click()
        self.page.get_by_role("button", name="Edit transcript history hotkey").click()
        field = self.page.get_by_role("textbox", name="New hotkey")
        expect(field).to_be_focused()
        field.press("Control+Space")
        expect(self.page.locator("#modal")).to_contain_text("Record or stop")
        expect(self.page.get_by_role("button", name="Save hotkey")).to_be_disabled()
        self.assertFalse(self.page.evaluate("studio.live"))
        field.press("Alt+Shift+F8")
        self.page.get_by_role("button", name="Save hotkey").click()
        self.page.reload()
        expect(self.settings.get_by_label("Alt+Shift+F8", exact=True)).to_be_visible()
        self.page.keyboard.press("Escape")
        for chord in ["Alt+Shift+v", "Alt+Shift+F10"]:
            self.page.keyboard.press(chord)
            expect(self.page.locator("#modal")).to_be_hidden()
        self.page.keyboard.press("Alt+Shift+F8")
        expect(self.page.locator("#modal [data-recents]")).to_be_visible()
        self.page.keyboard.press("Escape")
        self.entry.click()
        hotkeys.click()
        self.page.get_by_role("button", name="Edit record or stop hotkey").click()
        field.press("Control+F7")
        self.page.get_by_role("button", name="Save hotkey").click()
        self.page.get_by_role("button", name="Edit record a note hotkey").click()
        field.press("Alt+F8")
        self.page.get_by_role("button", name="Save hotkey").click()
        self.page.keyboard.press("Escape")
        expect(self.page.locator("main .keys")).to_have_attribute("aria-label", "Ctrl+F7")
        # Once unbound, Ctrl+Space can activate a focused button through the browser's normal Space handling.
        self.page.locator("main").focus()
        self.page.keyboard.press("Control+Space")
        self.assertFalse(self.page.evaluate("studio.live"))
        self.page.keyboard.press("Control+F7")
        self.assertTrue(self.page.evaluate("studio.live"))
        self.page.keyboard.press("Control+F7")
        self.page.keyboard.press("Alt+F8")
        self.assertTrue(self.page.evaluate("studio.live && studio.mode === 'Notes'"))
        self.page.keyboard.press("Alt+F8")
        self.entry.click()
        hotkeys.click()
        self.page.get_by_role("button", name="Restore default hotkeys").click()
        expect(self.settings.get_by_label("Alt+Shift+V", exact=True)).to_be_visible()
        self.page.keyboard.press("Escape")
        self.page.keyboard.press("Alt+Shift+v")
        expect(self.page.locator("#modal [data-recents]")).to_be_visible()

    def test_history_uses_the_v_character_and_cancel_preserves_it(self):
        self.entry.click()
        self.section("Hotkeys").click()
        edit = self.page.get_by_role("button", name="Edit transcript history hotkey")
        edit.click()
        self.page.get_by_role("textbox", name="New hotkey").press("Control+F7")
        self.page.get_by_role("button", name="Cancel", exact=True).click()
        expect(edit).to_be_focused()
        self.page.keyboard.press("Escape")
        self.page.locator("main").focus()
        press_letter = """([key, code]) => document.activeElement.dispatchEvent(new KeyboardEvent('keydown', {
          key, code, altKey: true, shiftKey: true, bubbles: true, cancelable: true
        }))"""
        self.page.evaluate(press_letter, ["K", "KeyV"])
        expect(self.page.locator("#modal")).to_be_hidden()
        self.page.evaluate(press_letter, ["V", "KeyU"])
        expect(self.page.locator("#modal [data-recents]")).to_be_visible()

    def test_model_change_restores_the_home_row_with_its_new_label(self):
        opener = self.page.locator(".setuprow[data-go=Models]")
        opener.click()
        self.settings.get_by_role("button", name="Use this model").click()
        self.page.keyboard.press("Escape")
        expect(opener).to_contain_text("R2T2")
        expect(opener).to_be_focused()

    def test_meeting_model_download_preserves_recording_and_speech_model(self):
        self.entry.click()
        self.section("Capture modes").click()
        self.settings.get_by_role("button", name="Meeting", exact=True).click()
        self.settings.get_by_role("button", name="Start recording", exact=True).click()
        shortcut = self.settings.get_by_role("button", name="Get speaker model")
        expect(shortcut).to_be_visible(timeout=1500)
        shortcut.click()
        expect(self.section("Models")).to_have_attribute("aria-current", "page")
        link = self.settings.get_by_role("link", name="Download diarization model")
        expect(link).to_be_focused()
        artifact = "Nemotron-3-Diarization.q8_0.gguf"
        # Exercise the browser's download handoff with a tiny response at the verified catalog URL, never fetch the real 107 MB during tests.
        url = f"https://huggingface.co/nvidia/Nemotron-3-Diarization/resolve/52a432672732425e4c19765b9fec9b5810e6f4ba/{artifact}?download=true"
        self.page.context.route("https://huggingface.co/**", lambda route: route.fulfill(
            content_type="application/octet-stream", headers={"Content-Disposition": f'attachment; filename="{artifact}"'},
            body=b"test model payload") if route.request.url == url else route.abort())
        with self.page.expect_download(timeout=5000) as event:
            link.click()
        download = event.value
        self.assertEqual(download.suggested_filename, artifact)
        self.assertEqual(Path(download.path()).read_bytes(), b"test model payload")
        expect(self.settings).to_be_visible()
        expect(self.settings.locator(".listrow").filter(has_text="Moondream Parakeet")).to_contain_text("Selected")
        self.section("Capture modes").click()
        self.settings.get_by_role("button", name="Stop recording", exact=True).click()

    def test_last_result_and_reminder_controls_above_settings(self):
        self.page.clock.install()
        self.entry.click()
        self.section("Recording reminders").click()
        self.settings.get_by_role("button", name="Test recording reminder").click()
        reminder = self.settings.get_by_role("region", name="Recording reminder", exact=True)
        reminder.get_by_role("button", name="Dismiss").click()
        expect(reminder).to_be_hidden()
        self.section("Capture modes").click()
        self.settings.get_by_role("button", name="Start recording", exact=True).click()
        self.settings.get_by_role("button", name="Stop recording", exact=True).click()
        self.page.clock.fast_forward(5000)
        last_result = self.settings.get_by_role("button", name="View last result")
        last_result.click()
        expect(self.page.locator("#modal")).to_be_visible()
        self.page.keyboard.press("Escape")
        expect(last_result).to_be_focused()

    def test_capture_repaint_preserves_vocabulary_typing(self):
        self.page.goto(self.workspace_url + "#Vocabulary")
        sample = self.settings.get_by_label("Before correction")
        sample.fill("a utter lane b")
        sample.evaluate("el => el.setSelectionRange(2, 7)")
        self.page.evaluate("studio.toggle()")
        expect(sample).to_be_focused()
        self.assertEqual(sample.evaluate("el => [el.selectionStart, el.selectionEnd]"), [2, 7])
        expect(self.settings.locator("output")).to_have_text("a Utterlane b")
        self.settings.get_by_role("button", name="Add correction").click()
        heard = self.page.get_by_label("When a transcript says")
        heard.fill("test phrase")
        self.page.evaluate("studio.toggle()")
        expect(heard).to_be_focused()
        self.page.get_by_role("button", name="Save correction").click()
        written = self.page.get_by_label("Write it as")
        expect(written).to_be_focused()
        written.fill("A correction")
        self.page.get_by_role("button", name="Save correction").click()
        expect(self.settings.get_by_text("A correction", exact=True)).to_be_visible()

    def test_show_floating_controls_transfers_focus_without_stopping(self):
        self.entry.click()
        self.section("Capture modes").click()
        self.settings.get_by_role("button", name="Start recording", exact=True).click()
        self.settings.get_by_role("button", name="Show floating controls").click()
        expect(self.settings).to_be_hidden()
        hud = self.page.locator("#studio-hud")
        expect(hud.get_by_role("button", name="Move floating controls")).to_be_focused()
        expect(hud.locator(".hud-record")).to_be_visible()
        self.assertTrue(self.page.evaluate("studio.live"))
        hud.locator(".hud-record").click()
        self.assertFalse(self.page.evaluate("studio.live"))

    def test_legacy_links_and_narrow_left_navigation(self):
        self.page.set_viewport_size({"width": 360, "height": 640})
        self.page.emulate_media(color_scheme="dark")
        for name in ("Settings", "Models", "Vocabulary", "Capture modes", "Storage & privacy", "Audio routes", "Engine"):
            with self.subTest(link=name):
                self.page.goto(self.workspace_url + "#" + quote(name))
                selected = self.section("General" if name == "Settings" else name)
                expect(selected).to_have_attribute("aria-current", "page")
                nav = self.settings.get_by_role("navigation").bounding_box()
                pane = self.settings.get_by_role("region").bounding_box()
                self.assertLessEqual(nav["x"] + nav["width"], pane["x"] + 1)
                self.assertLessEqual(pane["x"] + pane["width"], 360)
                self.assertTrue(self.settings.get_by_role("region").evaluate("el => el.scrollWidth <= el.clientWidth"))
        self.page.set_viewport_size({"width": 360, "height": 360})
        nav = self.settings.get_by_role("navigation")
        for button in nav.get_by_role("button").all():
            button.click()
            expect(button).to_be_in_viewport()
            expect(button).to_have_attribute("aria-current", "page")
        self.assertGreater(nav.evaluate("el => el.scrollTop"), 0)
        self.page.mouse.click(1, 1)
        expect(self.settings).to_be_hidden()
        self.page.locator("#rail").click()
        self.entry.click()
        self.settings.get_by_role("button", name="Close settings").click()
        expect(self.entry).to_be_focused()

    def test_tray_invoker_and_existing_guide_route(self):
        self.page.locator("[data-act=tray]").click()
        restore = self.page.get_by_role("button", name="Utterlane Dashboard")
        self.page.locator("#desk").get_by_role("button", name="Show HUD").click()
        gear = self.page.locator("#studio-hud [data-go=Settings]")
        gear.click()
        expect(self.section("General")).to_be_focused()
        self.page.keyboard.press("Escape")
        expect(gear).to_be_focused()
        expect(restore).to_be_visible()
        restore.click()
        self.page.goto(self.workspace_url + "#Getting%20started")
        for _ in range(3):
            self.page.locator("[data-act=pref-next]").click()
        routes = self.page.get_by_role("button", name="Configure audio routes")
        routes.click()
        expect(self.section("Audio routes")).to_have_attribute("aria-current", "page")
        self.page.go_back()
        expect(routes).to_be_focused()


if __name__ == "__main__":
    unittest.main(verbosity=2)
