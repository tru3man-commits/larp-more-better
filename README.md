# Larp More Better v0.9.0 Moonshot · AMD OpenRR

This experimental Windows x64 fork integrates OpenRR 0.2.3, AMD Anti-Lag 2 and AMD driver frame pacing with FSR frame generation. It is based on [Moonshot v0.9.0](https://github.com/larp-more-better/larp-more-better/commit/8f4174a289bdd4fb2d58dfbc92d0ca387393f826).

[Example settings](openrr-amd.toml) · [Local launch script](Launch-OpenRR.cmd) · [Credits](CREDITS.md) · [License](LICENSE)

**Set quality before launch.** Changing Ray Reconstruction quality during gameplay has caused a GPU hang (DXGI device removal and DRED device hang). The cause is unresolved.

## Build

Use the upstream Moonshot build prerequisites and a Visual Studio x64 developer prompt with Rust 1.98.1. From the repository root, run these commands.

```bat
git submodule update --init --recursive
cargo +1.98.1 build --release --locked -p larp --lib
cargo +1.98.1 build --release --manifest-path launcher\Cargo.toml -p larp-launcher
```

## Set up a separate Moonshot installation

1. Use a prepared [v0.9.0 installation](https://github.com/larp-more-better/larp-more-better/releases/tag/v0.9.0) with your own legally obtained title files. Back up the settings and binaries. This branch supplies source and configuration examples. Obtain the runtime dependencies separately.
2. Copy `target\release\larp_runtime.dll` into the installation root and `tools\`. Copy `launcher\target\release\larp-launcher.exe` and `Launch-OpenRR.cmd` to the root. Use the runtime compiler with this build. The original release manifest describes the upstream binaries.
3. Place OpenRR 0.2.3 at `bin\openrr\OpenNrRrRuntime.dll` with its `bin\openrr\opennr-rr\shaders\` directory. Put a compatible `nvngx_dlssd.dll` in `bin\streamline\` and the AMD FidelityFX loader, upscaler and frame generation DLLs in `bin\fsr\`.
4. Merge the keys in [openrr-amd.toml](openrr-amd.toml) into the matching sections of your existing `lmb.toml`. Keep your own setup and game path. Run `Launch-OpenRR.cmd` from the installation root. It uses the adjacent configuration, local data and cache, and the configured game directory.

## How the settings work

- **DLSS + Ray Reconstruction (OpenRR)** is the AMD compatibility selector. It saves `upscaler = "dlss"` and `ray_reconstruction = true`. The AMD path uses the OpenRR D3D12 ABI v4 directly. OpenRR reads weights from the model DLL. The DLSS model preset changes NVIDIA Super Resolution hints only.
- **Native** uses full render resolution. The sample uses explicit FSR 2× frame generation. Auto also resolves to FSR 2× when AMD OpenRR is active. FSR can temporarily handle upscaling during OpenRR initialization or when it is unavailable.
- **Latency Mode Off** disables Reflex. The two independent AMD switches under `[overrides]` take `"1"` to enable or `"0"` to disable. Restart after changing them.
- **AMD driver pacing** uses the FlipMeter interface for FSR 2× pairs on supported drivers. It requires an eligible foreground window covering the display. The built-in scheduler handles other cases. The FlipMeter interface is experimental and driver-dependent.

## Verification

A local Radeon RX 9070 XT run logged native 2560×1440 OpenRR processing and FSR 2×. Anti-Lag 2 updates and all three frame markers succeeded. FlipMeter reported successful pacing, briefly disengaged and resumed. These logs confirm activation during that run. Input latency and frame-time improvements were not measured.

Check `logs\openrr.log` for render entries and `logs\play.log.err` for `fg_state`, `AMD AntiLag2` and `AMD FlipMeter`. A FlipMeter result of zero reports successful pacing feedback for the preceding flip. The launcher label indicates runtime detection.

The runtime and launcher release builds passed locally, along with 14 focused OpenRR and pacing tests and 7 launcher selector tests. To repeat the focused tests, run the following from the root.

```bat
cargo +1.98.1 test --offline --locked -p larp-gpu --features larp-formats/bcpack --lib -- openrr a_lagging_cadence a_picture_is_never_due native_pacer_forces_sync_interval --test-threads=1
cargo +1.98.1 test --release --config profile.release.package.larp-launcher.debug-assertions=true --manifest-path launcher\Cargo.toml -p larp-launcher --bin larp-launcher openrr_selector_ -- --test-threads=1
```

The upstream project credits are in [CREDITS.md](CREDITS.md). The AMD Anti-Lag 2 header carries its own license notice. The FlipMeter declarations document the experimental driver interface.
