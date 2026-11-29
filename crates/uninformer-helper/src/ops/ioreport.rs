use core_foundation::base::TCFType;
use core_foundation::string::{CFString, CFStringRef};
use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
use core_foundation_sys::base::CFTypeRef;
use core_foundation_sys::dictionary::{CFDictionaryGetValue, CFDictionaryRef};
use std::ffi::c_void;

use uninformer_ipc::IoReportChannel;

#[link(name = "IOReport", kind = "dylib")]
unsafe extern "C" {
    fn IOReportCopyAllChannels(a: u64, b: u64) -> CFDictionaryRef;
    fn IOReportChannelGetGroup(item: CFDictionaryRef) -> CFStringRef;
    fn IOReportChannelGetSubGroup(item: CFDictionaryRef) -> CFStringRef;
    fn IOReportChannelGetChannelName(item: CFDictionaryRef) -> CFStringRef;
    fn IOReportChannelGetUnitLabel(item: CFDictionaryRef) -> CFStringRef;
}

/// Enumerate every IOReport channel. This is intentionally raw: callers decide
/// which groups/units are useful, and the helper does not hardcode a sensor set.
pub fn channels(group_filter: Option<&str>) -> Result<Vec<IoReportChannel>, String> {
    let all = unsafe { IOReportCopyAllChannels(0, 0) };
    if all.is_null() {
        return Err("IOReportCopyAllChannels returned NULL".to_string());
    }
    let key = CFString::new("IOReportChannels");
    let value = unsafe {
        CFDictionaryGetValue(all, key.as_CFTypeRef() as *const c_void)
    };
    if value.is_null() {
        unsafe { core_foundation_sys::base::CFRelease(all as CFTypeRef) };
        return Err("IOReport channel dictionary has no IOReportChannels".to_string());
    }
    let array = value as CFArrayRef;
    let count = unsafe { CFArrayGetCount(array) };
    let mut channels = Vec::with_capacity(count as usize);
    for index in 0..count {
        let item = unsafe { CFArrayGetValueAtIndex(array, index) } as CFDictionaryRef;
        if item.is_null() {
            continue;
        }
        let group = cf_string(unsafe { IOReportChannelGetGroup(item) });
        if let Some(filter) = group_filter {
            if group != filter {
                continue;
            }
        }
        channels.push(IoReportChannel {
            group,
            subgroup: cf_string(unsafe { IOReportChannelGetSubGroup(item) }),
            channel: cf_string(unsafe { IOReportChannelGetChannelName(item) }),
            unit: cf_string(unsafe { IOReportChannelGetUnitLabel(item) }),
        });
    }
    unsafe { core_foundation_sys::base::CFRelease(all as CFTypeRef) };
    Ok(channels)
}

fn cf_string(ptr: CFStringRef) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        unsafe { CFString::wrap_under_get_rule(ptr) }.to_string()
    }
}
