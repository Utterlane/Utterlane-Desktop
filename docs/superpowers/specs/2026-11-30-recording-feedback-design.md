# Recording readiness and waveform feedback

Require a selected, locally available speech model and engine before opening input for a new take. An actionable dialog opens Models or Engine. Check availability without loading the model synchronously; a configured engine that fails after Start must leave captured audio recoverable. Existing recordings remain accessible.

Separate measured quiet from stalled recognition and from a recognizer that is still preparing or has failed. Keep the native HUD appearance. Use Mobile’s [independent capture and publication cadence](https://github.com/lrq3000/Utterlane/commit/79b1c2bc033269b23247b12d1df066b0240b0c2d) as the model: maintain bounded RMS history without increasing inference work, coalesce publication, and interpolate in the visible Iced waveform between measured snapshots. Rendering must stop requesting animation frames when it settles or the HUD closes.

Checking the selected files first avoids starting a known-incomplete setup; loading weights synchronously would delay the first words. Interpolating in the widget avoids scheduling the entire workspace or recognition pipeline at display rate. Verify on Windows with synthetic capture and the approved public speech fixture; measure render cadence separately from subjective smoothness.
