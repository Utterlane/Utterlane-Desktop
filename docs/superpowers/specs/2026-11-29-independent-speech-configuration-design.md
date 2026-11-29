# Independent CrispASR and speech model selection

**Goal:** A user can run a compatible custom GGUF with Utterlane’s bundled CrispASR, or use a trusted external CrispASR with a catalog speech model, without reselecting the other component.

**Approach:** Bundle the executable in a private sibling directory and use the existing isolated CLI adapter. Linking a native library inside Utterlane would make the same choices possible but would expand the runtime and fault-isolation work. Splitting the pickers without a bundled engine would still require users to locate an executable for custom models.

**Settings:** Engine shows the current source and offers a trusted executable picker and return to Utterlane’s CrispASR. Models offers an independent GGUF picker and makes explicit catalog acquisition select the verified result. Keep the speaker model separate. Resolve only the exact bundled location or an explicitly selected external path. Keep legacy explicit paths, and validate a changed pair locally before saving; an unsuccessful change leaves the prior selection intact. With only one component present, retain the valid partial choice and explain what is missing. An in-flight take keeps its original selection.

**Proof:** In an isolated Windows preview, both default engine plus custom model and external engine plus catalog model must transcribe locally. Verify missing package behavior, incompatible selections, restart, and independence of the two controls. Do not ship model weights or switch recognition runtimes.
