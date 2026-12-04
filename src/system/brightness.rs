use std::time::{Duration, Instant};

use windows::core::{w, IUnknown, Interface, BSTR, VARIANT};
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, SetMonitorBrightness, PHYSICAL_MONITOR,
};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::Com::{
    CoCreateInstance, CoSetProxyBlanket, CLSCTX_INPROC_SERVER, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Wmi::{
    IEnumWbemClassObject, IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator,
    WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE, WBEM_INFINITE,
};

const POLL_INTERVAL: Duration = Duration::from_millis(600);

/// Reads and adjusts display brightness via WMI (internal laptop panels) with
/// DDC/CI physical-monitor fallback for external displays.
pub struct BrightnessMonitor {
    wmi: Option<IWbemServices>,
    method_path: Option<String>,
    last_poll_at: Instant,
    last_percent: Option<u8>,
}

impl BrightnessMonitor {
    pub fn new(now: Instant) -> Self {
        let mut mon = Self {
            wmi: init_wmi_services(),
            method_path: None,
            last_poll_at: now - POLL_INTERVAL,
            last_percent: None,
        };
        mon.refresh_now();
        mon
    }

    pub fn poll(&mut self, now: Instant) {
        if now.saturating_duration_since(self.last_poll_at) >= POLL_INTERVAL {
            self.last_poll_at = now;
            self.refresh_now();
        }
    }

    pub fn current_label(&self) -> String {
        match self.last_percent {
            Some(pct) => format!("{pct}%"),
            None => "--".to_string(),
        }
    }

    pub fn adjust_brightness(&mut self, delta_percent: i32) {
        if self.last_percent.is_none() || self.method_path.is_none() {
            self.refresh_now();
        }
        let current = self.last_percent.unwrap_or(50) as i32;
        let next = (current + delta_percent).clamp(0, 100) as u8;

        if self.wmi.is_none() {
            self.wmi = init_wmi_services();
        }
        if let (Some(services), Some(path)) = (&self.wmi, &self.method_path) {
            if set_wmi_brightness(services, path, next) {
                self.last_percent = Some(next);
                return;
            }
        }

        if set_ddc_brightness(next) {
            self.last_percent = Some(next);
        }
    }

    fn refresh_now(&mut self) {
        if self.wmi.is_none() {
            self.wmi = init_wmi_services();
        }
        if let Some(services) = &self.wmi {
            if let Some((pct, path)) = query_wmi_brightness(services) {
                self.last_percent = Some(pct);
                self.method_path = Some(path);
                return;
            }
        }
        if let Some(pct) = query_ddc_brightness() {
            self.last_percent = Some(pct);
        }
    }
}

unsafe fn set_proxy_blanket<T: Interface>(proxy: &T) {
    if let Ok(unk) = proxy.cast::<IUnknown>() {
        let _ = CoSetProxyBlanket(
            &unk,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            None,
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        );
    }
}

fn init_wmi_services() -> Option<IWbemServices> {
    unsafe {
        let locator: IWbemLocator =
            CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).ok()?;
        let services = locator
            .ConnectServer(
                &BSTR::from(r"root\WMI"),
                &BSTR::new(),
                &BSTR::new(),
                &BSTR::new(),
                0,
                &BSTR::new(),
                None,
            )
            .ok()?;
        set_proxy_blanket(&services);
        Some(services)
    }
}

unsafe fn exec_first_row(services: &IWbemServices, wql: &str) -> Option<IWbemClassObject> {
    let enum_obj: IEnumWbemClassObject = services
        .ExecQuery(
            &BSTR::from("WQL"),
            &BSTR::from(wql),
            WBEM_GENERIC_FLAG_TYPE(WBEM_FLAG_FORWARD_ONLY.0 | WBEM_FLAG_RETURN_IMMEDIATELY.0),
            None,
        )
        .ok()?;
    set_proxy_blanket(&enum_obj);

    let mut objs = [None];
    let mut returned = 0u32;
    let hr = enum_obj.Next(WBEM_INFINITE, &mut objs, &mut returned);
    if hr.is_err() || returned == 0 {
        return None;
    }
    objs[0].take()
}

fn query_wmi_brightness(services: &IWbemServices) -> Option<(u8, String)> {
    unsafe {
        let obj = exec_first_row(
            services,
            "SELECT CurrentBrightness, InstanceName FROM WmiMonitorBrightness WHERE Active = TRUE",
        )?;

        let mut val = VARIANT::default();
        obj.Get(w!("CurrentBrightness"), 0, &mut val, None, None)
            .ok()?;
        let pct = u32::try_from(&val).ok()?.min(100) as u8;

        let mut inst_val = VARIANT::default();
        obj.Get(w!("InstanceName"), 0, &mut inst_val, None, None)
            .ok()?;
        let inst = BSTR::try_from(&inst_val).ok()?.to_string();

        // Query canonical __PATH from WmiMonitorBrightnessMethods so ExecMethod never relies on manual escaping.
        let method_path = if let Some(m_obj) =
            exec_first_row(services, "SELECT __PATH FROM WmiMonitorBrightnessMethods WHERE Active = TRUE")
        {
            let mut path_val = VARIANT::default();
            if m_obj.Get(w!("__PATH"), 0, &mut path_val, None, None).is_ok() {
                BSTR::try_from(&path_val)
                    .ok()
                    .map(|b| b.to_string())
                    .unwrap_or_else(|| {
                        let escaped = inst.replace('\\', "\\\\");
                        format!("WmiMonitorBrightnessMethods.InstanceName=\"{escaped}\"")
                    })
            } else {
                let escaped = inst.replace('\\', "\\\\");
                format!("WmiMonitorBrightnessMethods.InstanceName=\"{escaped}\"")
            }
        } else {
            let escaped = inst.replace('\\', "\\\\");
            format!("WmiMonitorBrightnessMethods.InstanceName=\"{escaped}\"")
        };

        Some((pct, method_path))
    }
}

fn set_wmi_brightness(services: &IWbemServices, method_path: &str, pct: u8) -> bool {
    unsafe {
        let mut class_obj: Option<IWbemClassObject> = None;
        if services
            .GetObject(
                &BSTR::from("WmiMonitorBrightnessMethods"),
                WBEM_GENERIC_FLAG_TYPE(0),
                None,
                Some(&mut class_obj),
                None,
            )
            .is_err()
        {
            return false;
        }
        let Some(class_obj) = class_obj else {
            return false;
        };

        let mut in_sig: Option<IWbemClassObject> = None;
        if class_obj
            .GetMethod(w!("WmiSetBrightness"), 0, &mut in_sig, std::ptr::null_mut())
            .is_err()
        {
            return false;
        }
        let Some(in_sig) = in_sig else {
            return false;
        };

        // WMI COM Put prefers VT_I4 (i32) for integer in-params; retry with typed (u32, u8) if needed.
        for (v_timeout, v_brightness) in [
            (VARIANT::from(1i32), VARIANT::from(pct as i32)),
            (VARIANT::from(1u32), VARIANT::from(pct)),
        ] {
            let Ok(in_params) = in_sig.SpawnInstance(0) else {
                return false;
            };
            if in_params.Put(w!("Timeout"), 0, &v_timeout, 0).is_ok()
                && in_params.Put(w!("Brightness"), 0, &v_brightness, 0).is_ok()
                && services
                    .ExecMethod(
                        &BSTR::from(method_path),
                        &BSTR::from("WmiSetBrightness"),
                        WBEM_GENERIC_FLAG_TYPE(0),
                        None,
                        &in_params,
                        None,
                        None,
                    )
                    .is_ok()
            {
                return true;
            }
        }
        false
    }
}

fn with_primary_physical_monitor<R>(f: impl FnOnce(&PHYSICAL_MONITOR) -> Option<R>) -> Option<R> {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut count = 0u32;
        GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut count).ok()?;
        if count == 0 {
            return None;
        }
        let mut monitors = vec![PHYSICAL_MONITOR::default(); count as usize];
        GetPhysicalMonitorsFromHMONITOR(hmon, &mut monitors).ok()?;
        let res = f(&monitors[0]);
        let _ = DestroyPhysicalMonitors(&monitors);
        res
    }
}

fn query_ddc_brightness() -> Option<u8> {
    with_primary_physical_monitor(|mon| unsafe {
        let mut min = 0u32;
        let mut cur = 0u32;
        let mut max = 0u32;
        if GetMonitorBrightness(mon.hPhysicalMonitor, &mut min, &mut cur, &mut max) != 0
            && max > min
        {
            let pct = (((cur.saturating_sub(min)) as f32 / (max - min) as f32) * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8;
            Some(pct)
        } else {
            None
        }
    })
}

fn set_ddc_brightness(pct: u8) -> bool {
    with_primary_physical_monitor(|mon| unsafe {
        let mut min = 0u32;
        let mut cur = 0u32;
        let mut max = 0u32;
        if GetMonitorBrightness(mon.hPhysicalMonitor, &mut min, &mut cur, &mut max) != 0
            && max > min
        {
            let target = min + (((max - min) as f32 * (pct as f32 / 100.0)).round() as u32);
            if SetMonitorBrightness(mon.hPhysicalMonitor, target.clamp(min, max)) != 0 {
                return Some(true);
            }
        }
        None
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Security::PSECURITY_DESCRIPTOR;
    use windows::Win32::System::Com::{
        CoInitializeEx, CoInitializeSecurity, COINIT_APARTMENTTHREADED,
        RPC_C_AUTHN_LEVEL_DEFAULT,
    };

    #[test]
    fn wmi_brightness_query_and_noop_set_roundtrip() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = CoInitializeSecurity(
                PSECURITY_DESCRIPTOR::default(),
                -1,
                None,
                None,
                RPC_C_AUTHN_LEVEL_DEFAULT,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
                None,
            );
        }
        if let Some(services) = init_wmi_services() {
            if let Some((pct, path)) = query_wmi_brightness(&services) {
                eprintln!("[brightness test] WMI active brightness={pct}% path={path}");
                assert!(pct <= 100);
                assert!(set_wmi_brightness(&services, &path, pct));
            }
        }
    }
}
