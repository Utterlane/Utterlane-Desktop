"""Exercise History retention through the offline sample workspace, using an installed Playwright Chromium."""
import os
import unittest
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


URL = (Path(__file__).resolve().parents[1] / "docs/mockup-design/index.html").as_uri()
ORCHARD_TEXT = "The gravel gives way to grass"


class RetentionTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.driver = sync_playwright().start()
        cls.browser = cls.driver.chromium.launch(channel=os.getenv("PLAYWRIGHT_CHANNEL"), args=["--mute-audio"])
        cls.addClassCleanup(cls.driver.stop)
        cls.addClassCleanup(cls.browser.close)

    def setUp(self):
        self.page = self.browser.new_page(color_scheme=os.getenv("MOCKUP_THEME", "light"), viewport={"width": 1280, "height": 850})
        self.addCleanup(self.page.close)
        self.errors = []
        self.page.on("pageerror", lambda error: self.errors.append(str(error)))
        # Freeze only the app clock: retentions cannot race real-time test steps on a busy machine.
        self.page.clock.install(time="2026-01-01T12:00:00Z")
        self.page.clock.pause_at("2026-01-01T12:01:00Z")
        self.page.goto(URL)
        self.main = self.page.get_by_role("main")
        self.dialog = self.page.locator("#modal")

    def tearDown(self):
        self.assertEqual(self.errors, [])

    def go(self, name):
        section = {"Settings": "Storage & privacy", "Capture modes": "Capture modes", "Audio routes": "Audio routes"}.get(name)
        settings = self.page.get_by_role("dialog", name="Settings", exact=True)
        if section:
            if not settings.is_visible():
                self.page.locator('.navitem[data-go="Settings"]').click()
            settings.locator(f'[data-settings-section="{section}"]').click()
            self.main = settings
        else:
            if settings.is_visible():
                self.page.keyboard.press("Escape")
            self.page.locator(f'.navitem[data-go="{name}"]').click()
            self.main = self.page.get_by_role("main")

    def retention(self, text, audio):
        self.go("Settings")
        self.main.locator('[data-change="pref-retain"]').set_checked(text)
        self.main.locator('[data-change="pref-retainAudio"]').set_checked(audio)

    def limits(self, seconds, mb):
        self.go("Settings")
        for label, limit in [("Maximum imported duration", seconds), ("Maximum imported size", mb)]:
            field = self.main.get_by_label(label)
            field.fill(str(limit) if limit else "")
        self.main.get_by_role("button", name="Apply import limits").click()

    def queue(self, folder=False):
        self.go("Imports")
        self.main.get_by_role("button", name="Add sample folder" if folder else "Add sample file").click()

    def finish(self):
        self.page.clock.fast_forward(6500)
        self.page.wait_for_function("studio.pending === 0")

    def import_history(self):
        self.go("Imports")
        self.main.get_by_role("button", name="View imports in History").click()
        expect(self.main.get_by_role("heading", name="History")).to_be_visible()
        expect(self.main.get_by_role("button", name="Imports", exact=True)).to_have_attribute("aria-pressed", "true")

    def close(self):
        self.dialog.get_by_role("button", name="Close dialog").click()

    def rows(self):
        return self.main.locator("#studio-record-list button")

    def recents(self):
        self.page.keyboard.press("Alt+Shift+v")
        expect(self.dialog.get_by_role("heading", name="Recent transcripts")).to_be_visible()

    def playable(self, count=1):
        players = self.dialog.locator("audio[controls]")
        expect(players).to_have_count(count)
        expect(self.dialog).to_contain_text("ynthetic")
        for player in players.all():
            elapsed = player.evaluate("""async audio => {
              await audio.play();
              await new Promise(resolve => audio.addEventListener('timeupdate', resolve, {once:true}));
              audio.pause();
              return audio.currentTime;
            }""")
            self.assertGreater(elapsed, 0)

    def take(self, mode):
        self.go("Capture modes")
        self.main.get_by_role("button", name=mode, exact=True).click()
        self.page.keyboard.press("Control+Space")
        self.page.clock.fast_forward(1500)
        self.page.keyboard.press("Control+Space")

    def test_file_and_folder_history_default(self):
        self.queue()
        self.queue(folder=True)
        self.finish()
        self.import_history()
        rows = self.rows()
        expect(rows).to_have_count(4)
        self.assertEqual(rows.locator("strong").all_text_contents(), ["Afternoon bells", "Rain on glass", "Orchard walk", "Orchard walk"])
        expect(rows.first).to_contain_text("Import")
        rows.last.click()
        expect(self.dialog).to_contain_text(ORCHARD_TEXT)
        expect(self.dialog.locator("audio")).to_have_count(0)
        self.close()
        self.recents()
        self.dialog.get_by_role("button", name="From inside the greenhouse", exact=False).click()
        expect(self.dialog).to_contain_text("From inside the greenhouse")

    def test_audio_only_history_and_temporary_transcript_with_same_id(self):
        self.retention(False, True)
        self.queue()
        self.finish()
        self.import_history()
        self.rows().first.click()
        expect(self.dialog).not_to_contain_text(ORCHARD_TEXT)
        expect(self.dialog.get_by_role("button", name="Copy to demo clipboard")).to_have_count(0)
        self.playable()
        self.close()
        self.main.get_by_role("searchbox").fill(ORCHARD_TEXT)
        expect(self.rows()).to_have_count(0)
        self.recents()
        expect(self.dialog.locator("[data-recents]")).not_to_contain_text(ORCHARD_TEXT)
        self.close()
        self.go("Home")
        expect(self.main).not_to_contain_text(ORCHARD_TEXT)
        self.go("Imports")
        self.main.get_by_role("button", name="View transcript").click()
        expect(self.dialog).to_contain_text(ORCHARD_TEXT)
        self.dialog.get_by_role("button", name="Copy to demo clipboard").click()
        expect(self.dialog).to_contain_text(ORCHARD_TEXT)

    def test_neither_and_pending_changes_do_not_add_permission(self):
        self.retention(False, False)
        self.queue()
        self.retention(True, True)
        self.finish()
        self.import_history()
        expect(self.rows()).to_have_count(0)
        self.queue()
        self.retention(False, False)
        self.retention(True, True)
        self.finish()
        self.import_history()
        expect(self.rows()).to_have_count(0)
        self.go("Imports")
        expect(self.main.get_by_role("button", name="View transcript")).to_have_count(2)
        self.go("History")
        self.main.get_by_role("button", name="All", exact=True).click()
        expect(self.rows()).to_have_count(4)

    def test_import_caps_preserve_text_and_original_queue(self):
        self.retention(True, True)
        self.queue(folder=True)
        self.limits(138, 5)
        self.limits(0, 0)
        self.finish()
        self.import_history()
        # Orchard exceeds the duration limit; Bells meets it but exceeds the size limit. Rain meets the size limit.
        for title, retained in [("Orchard walk", False), ("Rain on glass", True), ("Afternoon bells", False)]:
            self.rows().filter(has_text=title).click()
            expect(self.dialog.get_by_role("button", name="Copy to demo clipboard")).to_be_visible()
            if retained:
                self.playable()
            else:
                expect(self.dialog.locator("audio")).to_have_count(0)
                expect(self.dialog).to_contain_text("limit")
            self.close()
        self.go("Imports")
        expect(self.main.get_by_role("button", name="View transcript")).to_have_count(3)

    def test_live_bypasses_import_caps_and_legacy_results_open(self):
        self.retention(True, True)
        self.limits(60, 1)
        self.go("Capture modes")
        self.page.keyboard.press("Control+Space")
        self.page.clock.fast_forward(65000)
        self.page.keyboard.press("Control+Space")
        self.finish()
        self.go("History")
        self.rows().first.click()
        expect(self.dialog).to_contain_text("Let us meet")
        self.playable()
        self.close()
        self.rows().filter(has_text="Sound and memory").click()
        expect(self.dialog).to_contain_text("A familiar sound")
        self.playable()

    def test_notes_history_cannot_reopen_private_notebook_text(self):
        self.retention(False, True)
        self.take("Notes")
        self.finish()
        self.main.get_by_role("button", name="View last result").click()
        self.dialog.get_by_role("button", name="View Markdown").click()
        expect(self.dialog).to_contain_text("The quietest spot")
        self.close()
        self.go("History")
        self.rows().first.click()
        expect(self.dialog).not_to_contain_text("The quietest spot")
        expect(self.dialog.get_by_role("button", name="View Markdown")).to_have_count(0)
        self.close()
        self.rows().filter(has_text="The listening garden").click()
        self.dialog.get_by_role("button", name="View Markdown").click()
        expect(self.dialog).not_to_contain_text("The quietest spot")

    def test_recents_insertion_does_not_preview_unretained_editor_text(self):
        self.retention(False, True)
        self.take("Dictation")
        self.finish()
        self.recents()
        self.dialog.get_by_role("button", name="I have added the revised map", exact=False).click()
        expect(self.dialog).to_contain_text("I have added the revised map")
        expect(self.dialog).not_to_contain_text("Let us meet")
        self.close()
        self.main.get_by_role("button", name="Demo editor", exact=True).click()
        expect(self.dialog).to_contain_text("Let us meet")
        expect(self.dialog).to_contain_text("I have added the revised map")

    def test_equal_duration_allowed_and_audio_only_over_limit_skipped(self):
        self.retention(False, True)
        self.limits(138, 6)
        self.queue(folder=True)
        self.finish()
        self.import_history()
        expect(self.rows()).to_have_count(2)
        self.rows().filter(has_text="Afternoon bells").click()
        self.playable()
        expect(self.dialog).not_to_contain_text("The small bell rings")

    def test_text_expires_in_open_history_before_audio_then_entry_disappears(self):
        self.retention(True, True)
        audio_window = self.main.get_by_label("Audio retention window")
        self.assertEqual(audio_window.locator("option:checked").inner_text(), "1 hour")
        audio_window.select_option(label="6 hours")
        self.queue()
        self.finish()
        self.import_history()
        self.rows().first.click()
        self.page.clock.fast_forward(3_600_000)
        expect(self.dialog).not_to_contain_text(ORCHARD_TEXT)
        self.playable()
        self.close()
        self.go("Home")
        expect(self.main).not_to_contain_text("Orchard walk")
        self.recents()
        expect(self.dialog.locator("[data-recents]")).not_to_contain_text(ORCHARD_TEXT)
        self.close()
        self.import_history()
        self.rows().first.click()
        self.page.clock.fast_forward(5 * 3_600_000)
        expect(self.rows()).to_have_count(0)
        expect(self.dialog.locator("audio")).to_have_count(0)
        self.close()
        self.main.get_by_role("button", name="All", exact=True).click()
        expect(self.rows()).to_have_count(4)
        self.go("Imports")
        self.main.get_by_role("button", name="View transcript").click()
        expect(self.dialog).to_contain_text(ORCHARD_TEXT)
        expect(self.dialog.locator("audio")).to_have_count(0)

    def test_audio_expires_without_removing_text_or_leaving_a_playable_url(self):
        self.retention(True, True)
        self.main.get_by_label("Text retention window").select_option(label="Forever")
        self.queue()
        self.finish()
        self.import_history()
        self.rows().first.click()
        player = self.dialog.locator("audio")
        self.playable()
        old_url = player.get_attribute("src")
        self.page.clock.fast_forward(3_600_000)
        expect(player).to_have_count(0)
        expect(self.dialog).to_contain_text(ORCHARD_TEXT)
        self.assertTrue(self.page.evaluate("url => fetch(url).then(() => false, () => true)", old_url))
        self.close()
        self.recents()
        expect(self.dialog).to_contain_text(ORCHARD_TEXT)
        self.close()
        self.go("Imports")
        expect(self.main).to_contain_text("History: text")
        expect(self.main.locator(".listrow")).not_to_contain_text("History: text and audio")
        self.main.get_by_role("button", name="View transcript").click()
        expect(self.dialog.locator("audio")).to_have_count(0)

    def test_expiry_refreshes_open_recents_and_markdown_entry(self):
        self.take("Notes")
        self.finish()
        self.go("History")
        self.rows().first.click()
        self.dialog.get_by_role("button", name="View Markdown entry").click()
        expect(self.dialog).to_contain_text("The quietest spot")
        self.page.clock.fast_forward(3_600_000)
        expect(self.dialog).not_to_contain_text("The quietest spot")
        self.close()
        self.queue()
        self.finish()
        self.recents()
        expect(self.dialog).to_contain_text(ORCHARD_TEXT)
        search = self.dialog.get_by_role("searchbox")
        search.fill("footbridge")
        self.page.clock.fast_forward(3_600_000)
        expect(self.dialog).not_to_contain_text(ORCHARD_TEXT)
        expect(search).to_have_value("footbridge")
        expect(search).to_be_focused()
        expect(self.dialog).to_contain_text("No matching transcripts")
        search.fill("")
        expect(self.dialog).to_contain_text("The garden sounds different")

    def test_pending_windows_only_shorten_and_long_windows_keep_their_deadline(self):
        self.retention(True, True)
        self.main.get_by_label("Text retention window").select_option(label="90 days")
        self.main.get_by_label("Audio retention window").select_option(label="30 days")
        self.queue()
        self.go("Settings")
        self.main.get_by_label("Audio retention window").select_option(label="7 days")
        self.main.get_by_label("Audio retention window").select_option(label="Forever")
        self.finish()
        self.import_history()
        self.rows().first.click()
        day = 86_400_000
        self.page.clock.fast_forward(7 * day)
        expect(self.dialog.locator("audio")).to_have_count(0)
        expect(self.dialog).to_contain_text(ORCHARD_TEXT)
        # One native browser timer cannot represent 90 days. Cross the timer's maximum delay in bounded steps.
        for _ in range(4):
            self.page.clock.fast_forward(20 * day)
        expect(self.dialog).to_contain_text(ORCHARD_TEXT)
        self.page.clock.fast_forward(3 * day)
        expect(self.rows()).to_have_count(0)
        expect(self.dialog).not_to_contain_text(ORCHARD_TEXT)

    def test_lecture_mode_gates_and_ordered_append(self):
        self.retention(True, True)
        self.take("Lecture")
        self.finish()
        self.go("History")
        expect(self.rows()).to_have_count(4)
        self.go("Capture modes")
        self.main.locator('[data-key="audio"]').click()
        self.go("Audio routes")
        self.main.get_by_label("Configure routes for").select_option(label="Lecture")
        self.main.get_by_label("Room microphone").check()
        self.take("Lecture")
        self.finish()
        self.go("History")
        self.rows().first.click()
        expect(self.dialog).not_to_contain_text("A room changes")
        self.playable(2)
        self.close()
        self.take("Dictation")
        self.page.keyboard.press("Control+Space")
        self.main.get_by_role("button", name="Append to take", exact=False).click()
        self.page.keyboard.press("Control+Space")
        self.finish()
        self.go("History")
        expect(self.rows()).to_have_count(6)
        self.rows().first.click()
        contents = self.dialog.inner_text()
        self.assertLess(contents.index("Let us meet"), contents.index("One more thing"))
        self.playable()


if __name__ == "__main__":
    unittest.main(verbosity=2)
