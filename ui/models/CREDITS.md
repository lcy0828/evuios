# EvuiOS 3D Vehicle Model Credits & Licenses

The offline `.glb.gz` vehicle models bundled in `ui/models/` are adapted from community open-licensed 3D models and remain subject to their respective upstream asset licenses (separate from EvuiOS source code):

## 1. `model_3.glb.gz` — 2024 Tesla Model 3 (Highland)
- **Original Author / Uploader**: RBLXSupercars / brandonleong28
- **Adapted Upstream Source**: [e96031413/TESLA-Model3](https://github.com/e96031413/TESLA-Model3) (`public/models/highland/highland.glb`)
- **Asset License**: [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)
- **Changes Made for EvuiOS**: Reoriented to +Z forward / +Y up, centered and grounded at `Y = 0`, normalized to 4.72 m length, grouped primitives by semantic automotive material slot for real-time PBR clearcoat painting and wrap UV projection, simplified dense non-paint submeshes with `meshoptimizer`, and gzip-compressed for offline in-car loading.

## 2. `model_y.glb.gz` — 2026 Tesla Model Y Performance (Juniper)
- **Original Author**: BloxBloger ([Sketchfab](https://sketchfab.com/3d-models/2026-tesla-model-y-performance-8a0bc252f9da4015a02a7bd99efd4847))
- **Adapted Upstream Source**: [jamesalmeida/tesla-infotainment](https://github.com/jamesalmeida/tesla-infotainment) (`public/car-models/tesla-model-y-2026.glb`)
- **Asset License**: [CC BY-NC 4.0](https://creativecommons.org/licenses/by-nc/4.0/) (Non-Commercial)
- **Changes Made for EvuiOS**: Decompressed `EXT_meshopt_compression` / `KHR_mesh_quantization` to standard glTF 2.0, reoriented to +Z forward / +Y up, centered and grounded at `Y = 0`, normalized to 4.75 m length, grouped primitives by semantic automotive material slot for real-time PBR clearcoat painting and wrap UV projection, simplified dense tire/trim submeshes with `meshoptimizer`, and gzip-compressed for offline in-car loading.

> Unofficial community project; not affiliated with or endorsed by Tesla, Inc.
