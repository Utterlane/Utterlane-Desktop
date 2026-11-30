# HUD transcription progress

Implement the approved **B · Soft stripes** preview. After Stop, the waveform area becomes a rounded progress track with a soft violet-to-blue fill and fine moving diagonal stripes. The left edge starts at zero and the right edge reaches the full width at 100%. The stripes only move inside the measured fill and stop when decoding completes or motion is disabled. The live waveform immediately takes precedence when another take starts.

Inside the bar, place **Transcribing** at the left, with an approximate time remaining to its right. Until timed samples support an estimate, show **Estimating…** for measured work or **Time unavailable** when neither progress nor time is known. At 100% show **Finishing…**, not a zero-second countdown. Use compact equivalents only when needed for fit. Keep the last caption below the bar. Retain the existing nonactivating HUD surfaces and use their current theme and magnification.
