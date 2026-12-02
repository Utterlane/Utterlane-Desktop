# SPDX-License-Identifier: Apache-2.0
"""Adapt the pinned CrispASR Sortformer source without modifying its checkout."""

import pathlib
import sys


def insert_once(text, anchor, addition):
    if text.count(anchor) != 1:
        raise ValueError(f"CrispASR Sortformer source changed at {anchor.strip()!r}")
    return text.replace(anchor, anchor + addition, 1)


def adapt(text):
    # Mobile's tools/native_stream_options.py uses the same profile fields and distinguishes an empty batch from a failed drain.
    text = insert_once(text, "struct nemotron3_diar_context {\n", "    unsigned forwards = 0;\n")
    text = insert_once(text, "struct nemotron3_diar_stream {\n", "    bool failed = false;\n")
    text = insert_once(text, "    if (!run_chunk(c, x_rows, N, mask, lg))\n        return false;\n", "    ++c->forwards;\n")
    anchor = "    if (!n3d_stream_drain(st, false, lg))\n        return nullptr;\n"
    if text.count(anchor) != 1:
        raise ValueError("CrispASR Sortformer push changed")
    text = text.replace(anchor, "    if (!n3d_stream_drain(st, false, lg)) {\n        st->failed = true;\n        return nullptr;\n    }\n", 1)
    text = insert_once(text, "    const bool ok = n3d_stream_drain(st, true, lg);\n", "    st->failed = st->failed || !ok;\n")
    return text + """
void utterlane_speaker_profile(nemotron3_diar_context* model) {
    model->hp.cache_len = 192;
    model->hp.s_fifo_len = 192;
    model->hp.s_update_period = 160;
}

bool utterlane_speaker_failed(const nemotron3_diar_stream* stream) {
    return stream->failed;
}

unsigned utterlane_speaker_forwards(const nemotron3_diar_context* model) {
    return model->forwards;
}
"""


if __name__ == "__main__":
    source, output = map(pathlib.Path, sys.argv[1:])
    output.write_text(adapt(source.read_text(encoding="utf-8")), encoding="utf-8")
