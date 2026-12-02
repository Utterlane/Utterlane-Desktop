# Live recording clock

The floating controls show elapsed recording time after the controller confirms live audio and while the input remains active, including the 500 ms capture tail. The next take gets a fresh clock. Opening the HUD mid-take shows the elapsed time immediately. Imports and finalization have no recording clock.

The compact label goes in the same bar as the recording controls: beside the mode on Iced and beside Stop on AppKit. It uses secondary text and keeps Stop and the other controls reachable. At narrow Iced widths, the mode and time can stack within the existing bar. Show seconds below a minute, minutes and seconds below an hour, hours and minutes below a day, and days and hours thereafter: `30s`, `1min 30s`, `1h 30min`, `1d 2h`.

Use the existing capture-ready state and a monotonic timestamp; a one-second UI wake runs only while the live clock can be seen. This avoids counting startup as recording, moving the clock backward on a wall-clock change, or adding periodic controller traffic. Verify unit transitions, consecutive takes, hidden/reopened HUD, the Stop tail, narrow controls and both themes. Keep the approved browser mockup as the baseline.
