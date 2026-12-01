# Desktop model selection

## Intent

Match the approved Blue Harmony row hierarchy and let people choose a model at a glance. A model must remain selected until its replacement has passed the existing integrity and engine compatibility checks.

## Approach

Use the selection itself instead of a separate pair of import and download actions on every model row. Each speech entry shows a radio control, its name and a human-readable size; the active model also says Selected. Selecting an installed artifact verifies it without network traffic. Selecting a missing artifact shows a confirmation with its name, size, and source. A failed local verification leaves the current selection intact and offers the same confirmation before any replacement download. Cancel and Escape preserve the current selection. Show a transfer or verification status without hiding the selected model behind an optimistic change.

Keep one **Choose custom speech model…** action for compatible local GGUFs, including catalog files chosen outside the app's managed model store. An original catalog filename uses the pinned size and hash with either **Use in place** or **Copy into Utterlane**. Other filenames use the usual CrispASR compatibility check. Show the selected external path next to its picker. Keep speech and engine controls unavailable until the controller acknowledges the speech-model selection. Speaker labeling stays independent and optional, with its own local-file action and compact selection. No model is downloaded merely by opening Settings.

## Verification

Check rows and keyboard activation in both themes and at narrow width; exercise missing, installed, damaged and cancelled selections through the normal Settings handlers. Verify the selected speech model and optional speaker selection do not replace one another. Use disposable fixtures, without downloading model weights or changing the active app's configuration.
