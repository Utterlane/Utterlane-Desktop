# Independent CrispASR and speech model selection

**Goal:** A user can run a compatible custom GGUF with Utterlane’s bundled CrispASR, or use a trusted external CrispASR with a catalog speech model, without reselecting the other component.

**Approach:** Bundle the executable in a private sibling directory and use the existing isolated CLI adapter. Linking a native library inside Utterlane would make the same choices possible but would expand the runtime and fault-isolation work. Splitting the pickers without a bundled engine would still require users to locate an executable for custom models.

**Settings:** Engine shows the current source and offers a trusted executable picker and return to Utterlane’s CrispASR. Models offers an independent GGUF picker and makes explicit catalog acquisition select the verified result. Keep the speaker model separate. Resolve only the exact bundled location or an explicitly selected external path. Keep legacy explicit paths, and validate a changed pair locally before saving; an unsuccessful change leaves the prior selection intact. With only one component present, retain the valid partial choice and explain what is missing. An in-flight take keeps its original selection.

**Proof:** In an isolated Windows preview, both default engine plus custom model and external engine plus catalog model must transcribe locally. Verify missing package behavior, incompatible selections, restart, and independence of the two controls. Do not ship model weights or switch recognition runtimes.

**Local model storage:** After a user picks a local speech or speaker GGUF, show **Use in place**, **Copy into Utterlane**, and **Cancel**. Use in place stores only the model reference, with no byte-for-byte copy or link in app data, including during inference. A moved file must be selected at its new location. Copy installs a checked private copy without modifying the original; cancel leaves the active choice intact. Use the same catalog digest in either branch and preserve old installations and saved speaker selections. Reverify speaker references at restore and labeling. Downloads remain copies.
