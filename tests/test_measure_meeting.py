import unittest

from scripts.measure_meeting import decode_statistics, verify_pair


def sample(mode):
    return {
        "labels": mode,
        "threads": 4,
        "fixture_frames": 1_132_800,
        "raw_sha256": "same text",
        "request_frames": [96_000, 112_000],
        "request_owned_ranges": [[0, 80_000], [16_000, 112_000]],
        "first_activity_ms": 2000 if mode == "on" else None,
        "first_provisional_ms": 7000 if mode == "on" else None,
        "first_accepted_label_ms": None,
        "stop_ms": 70_801,
        "stop_to_labels_ms": 2500 if mode == "on" else None,
    }


class MeetingMetricsTests(unittest.TestCase):
    def test_percentiles_keep_request_count_and_distinguish_missing(self):
        self.assertEqual(decode_statistics([]), {
            "decoder_requests": 0, "decode_p50_ms": None, "decode_p95_ms": None,
        })
        self.assertEqual(decode_statistics([5, 1, 4, 2]), {
            "decoder_requests": 4, "decode_p50_ms": 3, "decode_p95_ms": 5,
        })

    def test_accepts_a_pair_without_observed_accepted_word_label(self):
        verify_pair(sample("off"), sample("on"))

    def test_accepts_a_visible_accepted_word_label_only_during_capture(self):
        on = sample("on")
        verify_pair(sample("off"), {**on, "first_accepted_label_ms": 14_000})
        with self.assertRaises(ValueError):
            verify_pair(sample("off"), {**on, "first_accepted_label_ms": on["stop_ms"] + 1})

    def test_rejects_mismatched_work_and_nonprogressive_or_swapped_labels(self):
        for field, value in (
            ("labels", "off"), ("threads", 6), ("fixture_frames", 1),
            ("raw_sha256", "different"), ("request_frames", [112_000, 96_000]),
            ("request_owned_ranges", [[0, 75_000], [16_000, 112_000]]),
            ("first_activity_ms", None), ("first_provisional_ms", 70_801),
            ("stop_to_labels_ms", None),
        ):
            with self.subTest(field=field), self.assertRaises(ValueError):
                verify_pair(sample("off"), {**sample("on"), field: value})
        with self.assertRaises(ValueError):
            verify_pair({**sample("off"), "first_accepted_label_ms": 50}, sample("on"))


if __name__ == "__main__":
    unittest.main()
