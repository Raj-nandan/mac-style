use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::time::Instant;

use windows::core::{w, Interface, Result, PCSTR};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext,
    ID3D11InputLayout, ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
    D3D11_BIND_INDEX_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_VERTEX_BUFFER,
    D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
    D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_NEVER,
    D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE,
    D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_INPUT_ELEMENT_DESC,
    D3D11_INPUT_PER_VERTEX_DATA, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD,
    D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_USAGE_IMMUTABLE, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R32G32_FLOAT,
    DXGI_FORMAT_R32_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISwapChain1, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, LoadCursorW, RegisterClassW, SetWindowPos,
    ShowWindow, HWND_TOPMOST, IDC_ARROW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::genie::capture::WindowSnapshot;
use crate::genie::mesh::{
    build_genie_index_buffer, write_genie_vertices, GenieDirection, GenieMeshParams, GenieVertex,
    GENIE_GRID_COLS, GENIE_GRID_ROWS,
};

const MINIMIZE_DURATION_SECS: f32 = 0.52;
const RESTORE_DURATION_SECS: f32 = 0.46;
const MAX_FRAME_STEP_SECS: f32 = 0.032;

const GENIE_HLSL: &str = r#"
Texture2D winTex : register(t0);
SamplerState winSamp : register(s0);

struct VSIn {
    float2 pos : POSITION;
    float2 uv  : TEXCOORD0;
    float  alpha : COLOR0;
};

struct PSIn {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
    float  alpha : COLOR0;
};

PSIn vs_main(VSIn input) {
    PSIn o;
    o.pos = float4(input.pos, 0.0, 1.0);
    o.uv = input.uv;
    o.alpha = input.alpha;
    return o;
}

float4 ps_main(PSIn input) : SV_TARGET {
    float4 c = winTex.Sample(winSamp, input.uv);
    return c * input.alpha;
}
"#;

pub struct CompletedGenieAnim {
    pub hwnd_raw: isize,
    pub deferred_restore: bool,
}

struct ActiveGenieAnim {
    hwnd_raw: isize,
    direction: GenieDirection,
    deferred_restore: bool,
    source_rect: RECT,
    target_rect: RECT,
    last_tick_at: Instant,
    elapsed_secs: f32,
    duration_secs: f32,
    srv: ID3D11ShaderResourceView,
}

pub struct GenieOverlay {
    hwnd: HWND,
    dock_hwnd: HWND,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    dcomp_device: IDCompositionDevice,
    _dcomp_target: IDCompositionTarget,
    _dcomp_visual: IDCompositionVisual,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    input_layout: ID3D11InputLayout,
    vb: ID3D11Buffer,
    ib: ID3D11Buffer,
    index_count: u32,
    sampler: ID3D11SamplerState,
    blend_state: ID3D11BlendState,
    raster_state: ID3D11RasterizerState,
    overlay_rect: RECT,
    visible: bool,
    high_res_timer_active: bool,
    anims: Vec<ActiveGenieAnim>,
    scratch_verts: Vec<GenieVertex>,
}

impl GenieOverlay {
    pub fn new(dock_hwnd: HWND, initial_bounds: RECT) -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None)?;
            let class_name = w!("MacStyleGenieOverlay");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(overlay_wnd_proc),
                hInstance: instance.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let width = (initial_bounds.right - initial_bounds.left).max(64);
            let height = (initial_bounds.bottom - initial_bounds.top).max(64);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOREDIRECTIONBITMAP,
                class_name,
                w!("MacStyleGenie"),
                WS_POPUP,
                initial_bounds.left,
                initial_bounds.top,
                width,
                height,
                None,
                None,
                instance,
                None,
            )?;

            let mut device_opt: Option<ID3D11Device> = None;
            let mut ctx_opt: Option<ID3D11DeviceContext> = None;
            let levels = [D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device_opt),
                None,
                Some(&mut ctx_opt),
            )?;
            let device = device_opt.expect("D3D11CreateDevice produced device");
            let context = ctx_opt.expect("D3D11CreateDevice produced context");

            let dxgi_device: IDXGIDevice = device.cast()?;
            let adapter = dxgi_device.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;

            let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width as u32,
                Height: height as u32,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap_chain = factory.CreateSwapChainForComposition(&device, &sc_desc, None)?;

            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)?;
            let dcomp_target = dcomp_device.CreateTargetForHwnd(hwnd, true)?;
            let dcomp_visual = dcomp_device.CreateVisual()?;
            dcomp_visual.SetContent(&swap_chain)?;
            dcomp_target.SetRoot(&dcomp_visual)?;
            dcomp_device.Commit()?;

            let rtv = create_backbuffer_rtv(&device, &swap_chain)?;

            let vs_blob = compile_shader("vs_main\0", "vs_4_0\0")?;
            let ps_blob = compile_shader("ps_main\0", "ps_4_0\0")?;
            let vs_bytes = std::slice::from_raw_parts(
                vs_blob.GetBufferPointer() as *const u8,
                vs_blob.GetBufferSize(),
            );
            let ps_bytes = std::slice::from_raw_parts(
                ps_blob.GetBufferPointer() as *const u8,
                ps_blob.GetBufferSize(),
            );

            let mut vs_opt = None;
            device.CreateVertexShader(vs_bytes, None, Some(&mut vs_opt))?;
            let vs = vs_opt.expect("vertex shader");

            let mut ps_opt = None;
            device.CreatePixelShader(ps_bytes, None, Some(&mut ps_opt))?;
            let ps = ps_opt.expect("pixel shader");

            let layout_desc = [
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"POSITION\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 8,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"COLOR\0".as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 16,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
            ];
            let mut input_layout_opt = None;
            device.CreateInputLayout(&layout_desc, vs_bytes, Some(&mut input_layout_opt))?;
            let input_layout = input_layout_opt.expect("input layout");

            let max_verts = (GENIE_GRID_COLS + 1) * (GENIE_GRID_ROWS + 1);
            let vb_desc = D3D11_BUFFER_DESC {
                ByteWidth: (max_verts * size_of::<GenieVertex>()) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let mut vb_opt = None;
            device.CreateBuffer(&vb_desc, None, Some(&mut vb_opt))?;
            let vb = vb_opt.expect("vertex buffer");

            let indices = build_genie_index_buffer();
            let index_count = indices.len() as u32;
            let ib_desc = D3D11_BUFFER_DESC {
                ByteWidth: (indices.len() * size_of::<u16>()) as u32,
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_INDEX_BUFFER.0 as u32,
                ..Default::default()
            };
            let ib_init = D3D11_SUBRESOURCE_DATA {
                pSysMem: indices.as_ptr() as *const c_void,
                ..Default::default()
            };
            let mut ib_opt = None;
            device.CreateBuffer(&ib_desc, Some(&ib_init), Some(&mut ib_opt))?;
            let ib = ib_opt.expect("index buffer");

            let samp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler_opt = None;
            device.CreateSamplerState(&samp_desc, Some(&mut sampler_opt))?;
            let sampler = sampler_opt.expect("sampler");

            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend_opt = None;
            device.CreateBlendState(&blend_desc, Some(&mut blend_opt))?;
            let blend_state = blend_opt.expect("blend state");

            let rast_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: false.into(),
                ..Default::default()
            };
            let mut rast_opt = None;
            device.CreateRasterizerState(&rast_desc, Some(&mut rast_opt))?;
            let raster_state = rast_opt.expect("raster state");

            Ok(Self {
                hwnd,
                dock_hwnd,
                device,
                context,
                swap_chain,
                rtv: Some(rtv),
                dcomp_device,
                _dcomp_target: dcomp_target,
                _dcomp_visual: dcomp_visual,
                vs,
                ps,
                input_layout,
                vb,
                ib,
                index_count,
                sampler,
                blend_state,
                raster_state,
                overlay_rect: initial_bounds,
                visible: false,
                high_res_timer_active: false,
                anims: Vec::new(),
                scratch_verts: Vec::with_capacity(max_verts),
            })
        }
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn is_active(&self) -> bool {
        !self.anims.is_empty()
    }

    pub fn is_animating_hwnd(&self, hwnd_raw: isize) -> bool {
        self.anims.iter().any(|a| a.hwnd_raw == hwnd_raw)
    }

    pub fn start_animation(
        &mut self,
        snapshot: &WindowSnapshot,
        target_rect: RECT,
        direction: GenieDirection,
        deferred_restore: bool,
        bounds_hint: RECT,
    ) -> Result<()> {
        let srv = create_texture_srv(
            &self.device,
            snapshot.tex_width,
            snapshot.tex_height,
            &snapshot.pixels_bgra,
        )?;

        self.anims.retain(|a| a.hwnd_raw != snapshot.hwnd_raw);

        let needed_bounds = union_rect(
            bounds_hint,
            union_rect(snapshot.screen_rect, target_rect),
        );
        self.ensure_overlay_bounds(needed_bounds)?;

        let duration_secs = match direction {
            GenieDirection::Minimize => MINIMIZE_DURATION_SECS,
            GenieDirection::Restore => RESTORE_DURATION_SECS,
        };

        // Stamp time AFTER texture upload & resize so frame 0 always starts cleanly at t = 0.0.
        let started = Instant::now();
        self.anims.push(ActiveGenieAnim {
            hwnd_raw: snapshot.hwnd_raw,
            direction,
            deferred_restore,
            source_rect: snapshot.screen_rect,
            target_rect,
            last_tick_at: started,
            elapsed_secs: 0.0,
            duration_secs,
            srv,
        });

        self.set_high_res_timer(true);
        self.show_behind_dock();
        let _ = self.render_frame();
        Ok(())
    }

    pub fn tick(&mut self, now: Instant) -> Vec<CompletedGenieAnim> {
        let mut completed = Vec::new();
        if self.anims.is_empty() {
            return completed;
        }

        for anim in &mut self.anims {
            let dt = now
                .saturating_duration_since(anim.last_tick_at)
                .as_secs_f32()
                .min(MAX_FRAME_STEP_SECS);
            anim.last_tick_at = now;
            anim.elapsed_secs = (anim.elapsed_secs + dt).min(anim.duration_secs);
        }

        let _ = self.render_frame();

        let mut i = 0;
        while i < self.anims.len() {
            if self.anims[i].elapsed_secs >= self.anims[i].duration_secs {
                let done = self.anims.remove(i);
                completed.push(CompletedGenieAnim {
                    hwnd_raw: done.hwnd_raw,
                    deferred_restore: done.deferred_restore,
                });
            } else {
                i += 1;
            }
        }

        if self.anims.is_empty() {
            self.set_high_res_timer(false);
            if self.visible {
                self.clear_and_hide();
            }
        }

        completed
    }

    fn set_high_res_timer(&mut self, enable: bool) {
        if self.high_res_timer_active == enable {
            return;
        }
        unsafe {
            if enable {
                let _ = timeBeginPeriod(1);
            } else {
                let _ = timeEndPeriod(1);
            }
        }
        self.high_res_timer_active = enable;
    }

    fn ensure_overlay_bounds(&mut self, bounds: RECT) -> Result<()> {
        let w = (bounds.right - bounds.left).max(64);
        let h = (bounds.bottom - bounds.top).max(64);
        let cur_w = self.overlay_rect.right - self.overlay_rect.left;
        let cur_h = self.overlay_rect.bottom - self.overlay_rect.top;

        if bounds.left == self.overlay_rect.left
            && bounds.top == self.overlay_rect.top
            && w == cur_w
            && h == cur_h
        {
            return Ok(());
        }

        unsafe {
            self.context.OMSetRenderTargets(None, None);
            self.rtv = None;
            self.swap_chain.ResizeBuffers(
                2,
                w as u32,
                h as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                Default::default(),
            )?;
            self.rtv = Some(create_backbuffer_rtv(&self.device, &self.swap_chain)?);
            self.overlay_rect = RECT {
                left: bounds.left,
                top: bounds.top,
                right: bounds.left + w,
                bottom: bounds.top + h,
            };
            let _ = SetWindowPos(
                self.hwnd,
                self.dock_hwnd,
                bounds.left,
                bounds.top,
                w,
                h,
                SWP_NOACTIVATE,
            );
        }
        Ok(())
    }

    fn show_behind_dock(&mut self) {
        let w = (self.overlay_rect.right - self.overlay_rect.left).max(64);
        let h = (self.overlay_rect.bottom - self.overlay_rect.top).max(64);
        unsafe {
            let _ = SetWindowPos(
                self.dock_hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                    | SWP_NOACTIVATE,
            );
            let _ = SetWindowPos(
                self.hwnd,
                self.dock_hwnd,
                self.overlay_rect.left,
                self.overlay_rect.top,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        self.visible = true;
    }

    fn clear_and_hide(&mut self) {
        unsafe {
            if let Some(rtv) = &self.rtv {
                let clear = [0.0f32, 0.0, 0.0, 0.0];
                self.context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
                self.context.ClearRenderTargetView(rtv, &clear);
                let _ = self.swap_chain.Present(0, Default::default());
                let _ = self.dcomp_device.Commit();
            }
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.visible = false;
    }

    fn render_frame(&mut self) -> Result<()> {
        let Some(rtv) = self.rtv.clone() else {
            return Ok(());
        };

        let ow = (self.overlay_rect.right - self.overlay_rect.left).max(1) as f32;
        let oh = (self.overlay_rect.bottom - self.overlay_rect.top).max(1) as f32;
        let ox = self.overlay_rect.left as f32;
        let oy = self.overlay_rect.top as f32;

        unsafe {
            let clear = [0.0f32, 0.0, 0.0, 0.0];
            self.context.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            self.context.ClearRenderTargetView(&rtv, &clear);

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: ow,
                Height: oh,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.context.RSSetViewports(Some(&[vp]));
            self.context.RSSetState(&self.raster_state);
            self.context.OMSetBlendState(&self.blend_state, None, 0xFFFF_FFFF);
            self.context.IASetInputLayout(&self.input_layout);
            self.context
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let stride = size_of::<GenieVertex>() as u32;
            let offset = 0u32;
            self.context.IASetVertexBuffers(
                0,
                1,
                Some(&Some(self.vb.clone())),
                Some(&stride),
                Some(&offset),
            );
            self.context.IASetIndexBuffer(
                &self.ib,
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16_UINT,
                0,
            );
            self.context.VSSetShader(&self.vs, None);
            self.context.PSSetShader(&self.ps, None);
            self.context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));

            for anim in &self.anims {
                let raw_t = (anim.elapsed_secs / anim.duration_secs).clamp(0.0, 1.0);

                write_genie_vertices(
                    &GenieMeshParams {
                        source_rect: anim.source_rect,
                        target_rect: anim.target_rect,
                        overlay_origin: (ox, oy),
                        overlay_size: (ow, oh),
                        direction: anim.direction,
                        raw_progress: raw_t,
                    },
                    &mut self.scratch_verts,
                );

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context.Map(&self.vb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
                ptr::copy_nonoverlapping(
                    self.scratch_verts.as_ptr(),
                    mapped.pData as *mut GenieVertex,
                    self.scratch_verts.len(),
                );
                self.context.Unmap(&self.vb, 0);

                self.context
                    .PSSetShaderResources(0, Some(&[Some(anim.srv.clone())]));
                self.context.DrawIndexed(self.index_count, 0, 0);
            }

            let empty_srv: [Option<ID3D11ShaderResourceView>; 1] = [None];
            self.context.PSSetShaderResources(0, Some(&empty_srv));

            let _ = self.swap_chain.Present(0, Default::default());
            let _ = self.dcomp_device.Commit();
        }
        Ok(())
    }
}

impl Drop for GenieOverlay {
    fn drop(&mut self) {
        self.set_high_res_timer(false);
        self.anims.clear();
        unsafe {
            if !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe fn compile_shader(entry: &str, target: &str) -> Result<windows::Win32::Graphics::Direct3D::ID3DBlob> {
    let mut blob = None;
    let mut errs = None;
    let res = D3DCompile(
        GENIE_HLSL.as_ptr() as *const c_void,
        GENIE_HLSL.len(),
        PCSTR::null(),
        None,
        None,
        PCSTR(entry.as_ptr()),
        PCSTR(target.as_ptr()),
        0,
        0,
        &mut blob,
        Some(&mut errs),
    );
    if let Err(e) = res {
        return Err(e);
    }
    Ok(blob.expect("shader blob"))
}

unsafe fn create_backbuffer_rtv(
    device: &ID3D11Device,
    swap_chain: &IDXGISwapChain1,
) -> Result<ID3D11RenderTargetView> {
    let backbuffer: ID3D11Texture2D = swap_chain.GetBuffer(0)?;
    let mut rtv_opt = None;
    device.CreateRenderTargetView(&backbuffer, None, Some(&mut rtv_opt))?;
    Ok(rtv_opt.expect("backbuffer RTV"))
}

fn create_texture_srv(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    pixels_bgra: &[u8],
) -> Result<ID3D11ShaderResourceView> {
    unsafe {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels_bgra.as_ptr() as *const c_void,
            SysMemPitch: width * 4,
            ..Default::default()
        };
        let mut tex_opt = None;
        device.CreateTexture2D(&desc, Some(&init), Some(&mut tex_opt))?;
        let tex = tex_opt.expect("texture2d");

        let mut srv_opt = None;
        device.CreateShaderResourceView(&tex, None, Some(&mut srv_opt))?;
        Ok(srv_opt.expect("shader resource view"))
    }
}

fn union_rect(a: RECT, b: RECT) -> RECT {
    RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}
