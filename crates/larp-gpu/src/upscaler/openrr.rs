//! OpenRR's AMD RR route owns a real FSR backend for every safe per-frame fallback.
//! The enclosing `Shared` is held by every recording list through GPU completion.

use super::*;

pub(super) struct OpenRr {
    fallback: FsrNativeBackend,
    context: Option<crate::openrr::Context>,
    config: NativePcUpscaleConfig,
    last_rr: bool,
}

impl OpenRr {
    pub(super) fn new(
        device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
        queue: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
        config: NativePcUpscaleConfig,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(control::openrr_host(), "OpenRR requires the actual AMD host adapter");
        // FSR creation is mandatory. An unavailable OpenRR context must never
        // leave an inert object that accepts the title's calls without output.
        let fallback = FsrNativeBackend::new(device, queue, config)?;
        let context = crate::openrr::Context::create(config.max_render, config.display)
            .inspect_err(|why| tracing::warn!(%why, "OpenRR context unavailable; FSR remains active"))
            .ok();
        Ok(Self { fallback, context, config, last_rr: false })
    }

    fn try_rr(&self, list: &HostList, inputs: &UpscaleInputs<'_>, guided: Option<&Guided>) -> Result<bool, crate::openrr::RecordError> {
        use crate::openrr::RecordError::Unavailable;
        let unavailable = |why: &str| Unavailable(why.to_owned());
        if !control::openrr_host() || !crate::openrr::ready() {
            return Err(unavailable("OpenRR is unavailable on this host"));
        }
        let context = self.context.as_ref().ok_or_else(|| unavailable("OpenRR context unavailable"))?;
        let guided = guided.ok_or_else(|| unavailable("OpenRR requires decoded guides and a camera"))?;
        if !dimensions_fit(inputs.render, inputs.display, self.config.max_render, self.config.display)
            || self.config.motion_vectors_at_display
        {
            // ABI 4's simple frame route is only validated for render-resolution MVs.
            return Err(unavailable("OpenRR does not support these frame dimensions or display-resolution motion vectors"));
        }
        let descs = inputs.descs.ok_or_else(|| unavailable("OpenRR is missing resource descriptions"))?;
        for (desc, extent) in [
            (&descs.color, inputs.render), (&descs.depth, inputs.render),
            (&descs.vectors, inputs.render), (&descs.output, inputs.display),
        ] {
            if !covers(desc, extent) {
                return Err(unavailable("OpenRR resources do not cover the frame"));
            }
        }
        for guide in [&guided.outputs.albedo, &guided.outputs.normal_roughness, &guided.outputs.specular]
            .into_iter().chain(guided.specular_hit())
        {
            if !covers(&unsafe { guide.GetDesc() }, inputs.render) {
                return Err(unavailable("OpenRR guides do not cover the render extent"));
            }
        }
        let mut matrices = control::matrices_of(&guided.view);
        if control::rr_camera_rh() {
            matrices = control::apply_rr_camera_rh(matrices);
        }
        if !matrices.iter().flatten().flatten().all(|v| v.is_finite()) {
            return Err(unavailable("OpenRR camera is not finite"));
        }
        // TitleFrame's vectors_scale is already in render pixels (unlike
        // Streamline's normalized mvecScale). Jitter is in render pixels too;
        // use the backend's signed jitter, not the unmodified decode jitter.
        let frame = crate::openrr::frame(
            inputs.render, inputs.jitter, inputs.vectors_scale, &matrices,
            inputs.reset || guided.carried_pose, inputs.depth_inverted, inputs.vectors_jittered,
            inputs.color.as_raw(), guided.outputs.albedo.as_raw(), guided.outputs.specular.as_raw(),
            guided.outputs.normal_roughness.as_raw(),
            guided.specular_hit().map_or(std::ptr::null_mut(), Interface::as_raw),
            inputs.depth.as_raw(), inputs.vectors.as_raw(), inputs.output.as_raw(),
        );
        list.hold(Box::new(guided.outputs.clone()));
        if let Some(hit) = &guided.override_hit {
            list.keep(hit);
        }
        context.record(frame, list.list())
    }
}

fn dimensions_fit(render: [u32; 2], display: [u32; 2], max_render: [u32; 2], expected: [u32; 2]) -> bool {
    !render.contains(&0) && !display.contains(&0)
        && render.iter().zip(max_render).all(|(&size, max)| size <= max)
        && display == expected
}

fn covers(desc: &D3D12_RESOURCE_DESC, extent: [u32; 2]) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count == 1 && desc.Width >= u64::from(extent[0]) && desc.Height >= extent[1]
}

impl PcUpscaler for OpenRr {
    fn phase_count(&self, render: u32, display: u32) -> i32 {
        control::jitter_phase_count_for(render, display, true, true)
    }

    fn record(&mut self, list: &HostList, inputs: &UpscaleInputs<'_>) -> Result<Evaluated, &'static str> {
        self.record_guided(list, inputs, None)
    }

    fn record_guided(&mut self, list: &HostList, inputs: &UpscaleInputs<'_>, guided: Option<&Guided>) -> Result<Evaluated, &'static str> {
        match self.try_rr(list, inputs, guided) {
            Ok(reset) => {
                self.last_rr = true;
                // FSR cannot reuse a history whose immediately preceding frame
                // was evaluated only by OpenRR.
                self.fallback.invalidate_history();
                return Ok(Evaluated { reconstructed: true, reset });
            }
            Err(crate::openrr::RecordError::Failed(why)) => {
                // Record may have appended commands or changed resource states.
                // Returning None/false would still submit that incomplete list.
                crate::host::fail(format_args!("OpenRR Record failed; refusing incomplete list submission: {why}"));
            }
            Err(crate::openrr::RecordError::Unavailable(why)) => {
                static MISSES: AtomicU64 = AtomicU64::new(0);
                let miss = MISSES.fetch_add(1, Relaxed);
                if miss < 8 || (miss + 1).is_power_of_two() {
                    tracing::warn!(%why, "OpenRR unavailable this frame; using FSR");
                }
            }
        }
        if let Some(context) = &self.context {
            context.missed();
        }
        // Orders a successful color-only OpenRR pass before FSR overwrites the
        // output UAV. Successful Record restored all input/output entry states.
        crate::barriers::compute_uav(list);
        let reset = inputs.reset || std::mem::take(&mut self.last_rr);
        let mut input = native_input(inputs, self.fallback.exposure())?;
        input.reset = reset;
        input.sharpness = crate::sharpen::strength();
        input.pre_exposure = crate::fsr::pre_exposure_override().unwrap_or(input.pre_exposure);
        let result = unsafe { self.fallback.evaluate(list.list(), &input) };
        native_result(inputs, result).map(|evaluated| Evaluated { reset, ..evaluated })
    }

    fn invalidate_history(&mut self) {
        if let Some(context) = &self.context {
            context.missed();
        }
        self.fallback.invalidate_history();
    }

    fn vram_bytes(&self) -> u64 {
        // The OpenRR ABI has no memory-usage query; do not invent an estimate.
        self.fallback.vram_bytes()
    }

    fn lists_done(&mut self) {
        self.fallback.lists_done();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_or_changed_dimensions_require_fsr_instead_of_record() {
        assert!(dimensions_fit([1280, 720], [3840, 2160], [1920, 1080], [3840, 2160]));
        for (render, display) in [([0, 720], [3840, 2160]), ([1921, 1080], [3840, 2160]),
            ([1280, 720], [1920, 1080]), ([1280, 720], [0, 2160])]
        {
            assert!(!dimensions_fit(render, display, [1920, 1080], [3840, 2160]));
        }
    }

    #[test]
    fn guides_must_cover_the_frame_and_be_single_sample_2d_textures() {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 1280, Height: 720,
            DepthOrArraySize: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        assert!(covers(&desc, [1280, 720]));
        assert!(!covers(&desc, [1920, 1080]));
        assert!(!covers(&D3D12_RESOURCE_DESC { DepthOrArraySize: 2, ..desc }, [1280, 720]));
        assert!(!covers(&D3D12_RESOURCE_DESC { SampleDesc: Default::default(), ..desc }, [1280, 720]));
    }
}
