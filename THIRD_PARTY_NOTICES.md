# Third-Party Notices

Vitra is built for publication and respects all upstream open-source licenses.

## `rust-glass`
- **Source:** https://github.com/MasterKPG/rust-glass
- **Copyright:** Copyright (c) 2026 Mohammad Amara
- **License:** Dual-licensed under MIT License and Apache License 2.0
- **Usage in Vitra:** The Liquid Glass optical shader math (squircle SDF, smooth-minimum fusion, quarter-circle bevel lens refraction, chromatic dispersion, bicubic mip-pyramid sampling, specular rim lighting, directional inner glow/shadow, press glow, and material presets) in `crates/vitra-glass` is adapted and ported from `rust-glass`'s WGSL shaders (`common.wgsl`, `glass.wgsl`, `blur.wgsl`, `stats.wgsl`) to OpenGL ES 3.20 GLSL.
