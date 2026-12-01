# Vendored Iced Tiny-Skia

The source and normalized manifest come from [`iced_tiny_skia` 0.14.1 on crates.io](https://crates.io/crates/iced_tiny_skia/0.14.1), archive SHA-256 `c267596d742714b1853cc10c3983a367762816fc4836bd3b79f76ce76787d6f8`. The crate uses Iced's [MIT license](LICENSE).

The local change is confined to `src/window/compositor.rs`: when upstream grouping leaves more than four changed regions, rasterize their bounding rectangle in one pass. The regression test checks ordinary sparse redraws, the empty case, and the clipped bounds of a fragmented redraw. Run it from the repository root with `cargo test --locked --offline --manifest-path crates/iced-app/Cargo.toml -p iced_tiny_skia --lib`.

When updating Iced, run `cargo tree --locked --manifest-path crates/iced-app/Cargo.toml -i iced_tiny_skia` to check which source Cargo selected. Compare upstream behavior and rerun the checks in [Common pitfalls](../../../../COMMON_PITFALLS.md#iced-tiny-skia-repeated-painting-on-gui-updates). Remove the Cargo patch only after verifying that the replacement preserves responsiveness and draws the same content.
