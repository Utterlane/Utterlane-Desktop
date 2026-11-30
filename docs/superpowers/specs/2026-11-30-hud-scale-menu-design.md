# HUD scale menu

Right-click the HUD move grip to see **+ font size** and **- font size**. Each command moves one step in the existing HUD scale setting and applies to the entire HUD, including the controls and captions. Save the same setting that Settings displays. Disable each command at its end of the 50%–300% range without wrapping. The move grip remains draggable, and the commands never start, stop, or retarget a take.

## Approach

Use the existing Iced HUD and its work-area layout, with a two-item menu under the grip. This keeps the commands in the same nonactivating surface on Windows and requires no new window. Linux currently has no qualified nonactivating HUD; the Iced menu will use the same code when that surface is available. Use AppKit’s contextual menu in the existing nonactivating macOS panel. A separate Settings popup would take focus, while a second percentage list would duplicate the Settings control. Settings remains the route for jumping directly to a given preset.

## Acceptance

Open the menu from the grip, step in both directions through nonuniform presets, and verify the saved value after reopening. Check both color schemes, end limits, dismissal, and input routing during an active take. The Iced menu also responds to the standard context-menu keys when the grip is focused. Native tests use an isolated workspace and never capture room audio. Record any missing native desktop coverage in the project TODO.
