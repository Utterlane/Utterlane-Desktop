# Desktop transcription workflow

Share capture and recognition resources without asking users to wait to start a live take. Keep original imports and recoverable live audio private and independent from delivery. The published HUD progress design remains the foundation for trustworthy progress and transient status.

## Background speech jobs

Imports label waiting jobs **Queued**. Running jobs show measured progress per file. Use a fraction only if the available work estimate supports it; otherwise show how much audio has actually been processed or an indeterminate processing status. A compact Home card is visible only while import work remains and links to Imports. Its count includes in-flight and waiting files, excludes recordings, failures awaiting explicit retry and finished files, and stays useful while imports are paused for live recognition.

Default to one background job and make a higher number opt-in. Jobs and the decoder's CPU threads are separate controls. Live capture starts immediately; background recognition pauses at a safe boundary and resumes after the live result is ready. Preserve completed work whenever the selected decoder can pause between windows. Pass explicit decoder thread and processor options only through a capable backend, and leave selection to the engine in **Auto** for any resource it can choose. Show unavailable capabilities accurately.

## Capture feedback and cancellation

Play distinct soft built-in cues shorter than 200 ms after confirmed capture and after a successful live transcript is ready. Each cue has Built-in, Custom and Off choices. Audio playback errors cannot change the capture or transcription outcome. A configurable double-press shortcut defaults to Escape; the first press shows a HUD warning and the second deliberate press within the confirmation interval stops and discards only that take. Key repeats or an expired confirmation cannot discard. Preserve application and dialog Escape behavior when no take is active.

## Automatic delivery

Default both automatic copy and automatic paste to on for live dictation. Expose independent options in Settings → General and snapshot them with the original destination. Paste only into a verified, unchanged target; when copy is on, an unavailable paste may still leave the words on the clipboard. Preserve independent Notes and archival routes, explicit copy and replayable recovery, and never treat an import as live dictation. Paste-only uses a platform route that does not leave the dictated text on the clipboard; when that route is unavailable, keep the transcript accessible and state what failed.
