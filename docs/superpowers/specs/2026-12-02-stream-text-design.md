# Stream text into the focused field

The opt-in **Type while recording** preference is off for both new and existing workspaces. It applies to shortcut-started Dictation and Agentic takes, where the editor is already focused. Home, Notes, Meetings, Lecture, imports, and retries keep their existing destinations. The setting is captured at Start.

Use the existing journal-committed segment feed to submit append-only text at the current cursor. Never output a tentative caption. Reuse the current-focus behavior without searching for or restoring a destination. Show a short explanation in Voice input that the field can change, text already sent cannot be retracted, and applications that block generated input may not accept it.

Direct Unicode input preserves the clipboard on Windows and macOS. X11 can be considered where a keyboard mapping can represent the complete chunk without altering desktop configuration; Wayland requires a separate authorized compositor input integration. If typing is unsupported, blocked, or partially submitted, keep the full transcript available and stop automatic typing for that take. Do not retry an uncertain input, issue backspaces, or fall back to a paste behind the user's back.

On builds without a direct-input adapter, Settings shows the option as unavailable. A previously enabled preference can be turned off to restore normal routing. Until then, the app explains the lack of direct input, honors independent Copy, and does not send an unexpected Paste.

Streaming replaces the final automatic paste for that shortcut take. Copy final text remains independent. At normal completion, send only a suffix if the independently published final has the already-submitted text as an exact prefix at a word boundary. If the final differs, use the result for manual recovery; never overwrite. New capture, Discard, Quit, and failed recognition end earlier streams. A model or vocabulary preference that requires full-text processing can still type the final result without intermediate text.

The alternatives were to paste each chunk (would overwrite the clipboard and weaken partial-send recovery), or to maintain and revise another application's composing text (operating-system and application-specific, and could edit content the user changed). Direct append-only input is the smallest viable cross-platform contract. Validate preference defaults, normal shortcut delivery, completion mismatch and partial transport, with real text insertion separately qualified on the available native environment.

The Windows private-desktop Settings journey verifies keyboard activation and persisted enable and disable in both themes. Unit checks cover UTF-16 submission, partial transport and text routing. The private desktop is not the Windows input desktop, so this run does not qualify insertion into a foreground editor. macOS still needs a native permission and insertion check; Linux sessions currently report that direct typing is unavailable.
