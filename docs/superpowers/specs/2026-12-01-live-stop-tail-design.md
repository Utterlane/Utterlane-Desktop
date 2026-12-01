# Keep the last half-second of a live take

An ordinary Stop keeps the current live inputs open for 500 ms so a speaker who presses Stop slightly early can finish their last word. Use one controller deadline for all modes and entry points, including a captions-only Lecture; use the same duration for Enter in the standalone recorder. Imported audio has no live input to extend. Stop before input is ready, device failure, explicit discard, and Quit still release immediately.

The controller keeps processing messages and audio during the tail. It shows that the input is still active, and repeated Stop does not reset the deadline or start another recording. The native recorder owns one set of inputs at a time; keep one explicit Start request and dispatch it after device release, behind any Quit already in the inbox and without waiting for final transcription. Sleeping inside a Stop handler would instead block the controller; adding a silent tail or waiting after device release would not capture the missing words.

Finalization starts after the tail and follows the existing journal, retention and delivery paths. Keep start sounds and recording reminders from firing anew during the tail. Test the old input's release time, queued Start, repeated Stop and immediate shutdown with isolated fixtures.
