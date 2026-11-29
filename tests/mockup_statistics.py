"""Check the offline Statistics workspace with the mockup's installed Playwright Chromium."""
import os
import unittest
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


MOCKUP = Path(__file__).resolve().parents[1] / "docs/mockup-design"


class StatisticsTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.driver = sync_playwright().start()
        cls.addClassCleanup(cls.driver.stop)
        cls.browser = cls.driver.chromium.launch(channel=os.getenv("PLAYWRIGHT_CHANNEL"))
        cls.addClassCleanup(cls.browser.close)

    def setUp(self):
        self.page = self.browser.new_page(timezone_id="America/New_York", viewport={"width": 1200, "height": 850})
        self.addCleanup(self.page.close)
        self.errors = []
        self.page.on("pageerror", lambda error: self.errors.append(str(error)))
        # This range crosses the spring DST change: seven local dates are not necessarily 168 hours.
        self.page.clock.set_fixed_time("2026-03-12T16:00:00Z")
        self.main = self.page.get_by_role("main")

    def tearDown(self):
        self.assertEqual(self.errors, [])

    def component(self):
        # Exercise the public renderer and hooks independently of the shell's navigation and timers.
        self.page.set_content('<main id="content"></main>')
        self.assertTrue((MOCKUP / "statistics.js").is_file(), "The Statistics renderer is missing")
        self.page.add_script_tag(path=MOCKUP / "statistics.js")
        for filename in ("studio.css", "statistics.css"):
            self.page.add_style_tag(path=MOCKUP / filename)
        self.page.evaluate("document.querySelector('main').innerHTML = usageStats.render()")

    def choose_session(self):
        self.main.get_by_label("Data source").select_option(label="This session")

    def metric(self, label):
        return self.main.get_by_text(label, exact=True).locator("xpath=following-sibling::dd[1]")

    def test_examples_are_separate_and_chart_is_readable_at_narrow_width(self):
        self.component()
        self.main.get_by_label("Data source").select_option(label="Example data")
        chart = self.main.get_by_role("table", name="Activity by date")
        expect(chart.get_by_role("row")).to_have_count(8)
        self.main.get_by_label("Date range").select_option(label="Last 30 days")
        expect(chart.get_by_role("row")).to_have_count(7)
        for theme, width in (("light", 1200), ("dark", 360)):
            self.page.emulate_media(color_scheme=theme)
            self.page.set_viewport_size({"width": width, "height": 800})
            expect(chart).to_be_visible()
            self.assertLessEqual(self.page.evaluate("document.documentElement.scrollWidth"), width)
            self.assertLessEqual(chart.bounding_box()["x"] + chart.bounding_box()["width"], width)
        self.choose_session()
        expect(self.main.get_by_text("No completed activity in this range.")).to_be_visible()
        expect(chart).to_have_count(0)
        expect(self.main.get_by_text("Estimated time saved", exact=True)).to_have_count(0)

    def test_personal_writing_calculations_exclude_other_audio_and_unknown_durations(self):
        self.component()
        self.choose_session()
        self.page.evaluate("""() => {
          const started = Date.now();
          const text = 'private-token '.repeat(120);
          usageStats.recordTake({mode:'Dictation', started, seconds:60, text});
          usageStats.recordTake({mode:'Notes', started, seconds:30, text:'one two three four five six'});
          usageStats.recordTake({mode:'Agentic', started, text:'untimed words'});
          usageStats.recordTake({mode:'Lecture', started, seconds:900, text});
          usageStats.recordTake({mode:'Meeting', started, seconds:3600, text});
          usageStats.recordImport({started, seconds:3000, text});
        }""")
        expect(self.metric("Live takes")).to_have_text("5")
        expect(self.metric("Imported files")).to_have_text("1")
        expect(self.metric("Writing words")).to_have_text("128")
        # Only the two timed writing takes: 126 words / 1.5 min = 84 wpm. 126/40 - 1.5 = 1.65 min, rounded to 2.
        expect(self.metric("Writing pace")).to_have_text("84 wpm")
        expect(self.metric("Estimated time saved")).to_have_text("2 min")
        expect(self.main).not_to_contain_text("private-token")
        expect(self.main.get_by_role("row").last.get_by_role("cell")).to_have_text(["5", "1"])

    def test_calendar_boundaries_and_no_typing_estimate_for_imports(self):
        self.component()
        self.choose_session()
        self.page.evaluate("""() => {
          usageStats.recordImport({started: new Date(2026,2,6).getTime()});
          usageStats.recordTake({mode:'Dictation', started:new Date(2026,2,5,23,59).getTime(), text:'one', seconds:600});
          usageStats.recordTake({mode:'Notes', started:new Date(2026,1,1).getTime(), text:'older words', seconds:5});
        }""")
        expect(self.metric("Live takes")).to_have_text("0")
        expect(self.metric("Imported files")).to_have_text("1")
        expect(self.main.get_by_text("Estimated time saved", exact=True)).to_have_count(0)
        self.main.get_by_label("Date range").select_option(label="Last 30 days")
        expect(self.metric("Live takes")).to_have_text("1")
        expect(self.metric("Estimated time saved")).to_have_text("0 min")
        self.main.get_by_label("Date range").focus()
        self.page.keyboard.press("End")
        expect(self.metric("Writing words")).to_have_text("3")
        expect(self.main.get_by_label("Date range")).to_be_focused()

    def test_workspace_counts_completions_with_history_off_and_resets_on_reload(self):
        self.page.goto((MOCKUP / "index.html").as_uri())
        nav = self.page.get_by_role("navigation", name="Workspace navigation")
        # Set the initial retention policy; the actual import and recording then run through user entry points.
        self.page.evaluate("Object.assign(prefs, {retain:false, retainAudio:false})")
        nav.get_by_role("button", name="Imports", exact=True).click()
        self.main.get_by_role("button", name="Add sample file").click()
        nav.get_by_role("button", name="Statistics", exact=True).click()
        self.choose_session()
        expect(self.metric("Imported files")).to_have_text("1", timeout=10000)
        expect(self.main.get_by_text("Estimated time saved", exact=True)).to_have_count(0)
        self.page.keyboard.press("Control+Space")
        self.page.keyboard.press("Control+Space")
        expect(self.metric("Live takes")).to_have_text("1", timeout=10000)
        self.assertGreater(int(self.metric("Writing words").inner_text()), 0)
        self.page.reload()
        self.choose_session()
        expect(self.main.get_by_text("No completed activity in this range.")).to_be_visible()

    def test_streaks_and_word_milestones_use_all_writing_days_in_the_selected_source(self):
        self.component()
        self.choose_session()
        current = self.metric("Current writing streak")
        best = self.metric("Best writing streak")
        milestone = self.main.get_by_role("progressbar", name="Next word milestone")
        expect(current).to_have_text("0 days")
        expect(milestone).to_have_attribute("value", "0")
        self.page.evaluate("""() => {
          const at = day => new Date(2026, 2, day, 11).getTime();
          // The older run crosses both the DST change and the seven-day chart boundary. Finish out of order.
          for (const day of [6,3,8,4,7,5]) {
            usageStats.recordTake({mode:'Notes', started:at(day), text:day === 3 ? 'a '.repeat(992) : 'b'});
          }
          usageStats.recordImport({started:at(9)});
          usageStats.recordTake({mode:'Lecture', started:at(9), text:'not writing'});
          usageStats.recordTake({mode:'Dictation', started:at(9), text:'   '});
        }""")
        expect(current).to_have_text("0 days")
        expect(best).to_have_text("6 days")
        self.page.evaluate("""() => {
          for (const day of [11,10]) {
            usageStats.recordTake({mode:'Agentic', started:new Date(2026,2,day,11).getTime(), text:'c'});
          }
        }""")
        for window in ("Last 7 days", "All time", "Last 30 days"):
            self.main.get_by_label("Date range").select_option(label=window)
            # Yesterday still counts, but the non-writing day on March 9 separates the two runs.
            expect(current).to_have_text("2 days")
            expect(best).to_have_text("6 days")
            expect(milestone).to_have_attribute("value", "999")
            expect(milestone).to_have_attribute("max", "1000")
        self.page.evaluate("usageStats.recordTake({mode:'Dictation', started:Date.now(), text:'d'})")
        expect(current).to_have_text("3 days")
        expect(milestone).to_have_attribute("value", "1000")
        expect(milestone).to_have_attribute("max", "10000")
        self.page.evaluate("usageStats.recordTake({mode:'Notes', started:Date.now(), text:'w '.repeat(999000)})")
        expect(current).to_have_text("3 days")
        expect(self.main.get_by_text("All word milestones reached.")).to_be_visible()
        expect(milestone).to_have_count(0)


if __name__ == "__main__":
    unittest.main(verbosity=2)
