use std::ptr::NonNull;

use objc2_core_foundation::{
    CFArray, CFDictionary, CFRetained, CFString, CFType,
};
use uninformer_ipc::IoReportChannel;

#[link(name = "IOReport", kind = "dylib")]
unsafe extern "C" {
    fn IOReportCopyAllChannels(a: u64, b: u64) -> *mut CFDictionary;
    fn IOReportChannelGetGroup(item: &CFDictionary) -> *const CFString;
    fn IOReportChannelGetSubGroup(item: &CFDictionary) -> *const CFString;
    fn IOReportChannelGetChannelName(item: &CFDictionary) -> *const CFString;
    fn IOReportChannelGetUnitLabel(item: &CFDictionary) -> *const CFString;
}

/// Enumerate every IOReport channel. This is intentionally raw: callers decide
/// which groups/units are useful, and the helper does not hardcode a sensor set.
pub fn channels(group_filter: Option<&str>) -> Result<Vec<IoReportChannel>, String> {
    let all = NonNull::new(unsafe { IOReportCopyAllChannels(0, 0) })
        .ok_or_else(|| "IOReportCopyAllChannels returned NULL".to_string())?;
    // SAFETY: IOReportCopyAllChannels follows the Core Foundation Create rule.
    let all = unsafe { CFRetained::<CFDictionary>::from_raw(all) };
    // SAFETY: IOReport documents the top-level value as a CFDictionary with
    // CFString keys; the channel list is a CFArray of CFDictionary values.
    let typed = unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(all) };
    let key = CFString::from_str("IOReportChannels");
    let value = typed
        .get(&key)
        .ok_or_else(|| "IOReport channel dictionary has no IOReportChannels".to_string())?;
    // SAFETY: The IOReportChannels value is documented as a CFArray.
    let array = unsafe { CFRetained::cast_unchecked::<CFArray<CFDictionary>>(value) };

    let mut channels = Vec::new();
    for item in array {
        let group = cf_string(unsafe { IOReportChannelGetGroup(&item) });
        if let Some(filter) = group_filter {
            if group != filter {
                continue;
            }
        }
        channels.push(IoReportChannel {
            group,
            subgroup: cf_string(unsafe { IOReportChannelGetSubGroup(&item) }),
            channel: cf_string(unsafe { IOReportChannelGetChannelName(&item) }),
            unit: cf_string(unsafe { IOReportChannelGetUnitLabel(&item) }),
        });
    }
    Ok(channels)
}

fn cf_string(ptr: *const CFString) -> String {
    let Some(ptr) = NonNull::new(ptr.cast_mut()) else {
        return String::new();
    };
    // SAFETY: IOReportChannelGet* returns a borrowed string owned by the
    // channel dictionary; retain it while converting to an owned Rust String.
    unsafe { CFRetained::<CFString>::retain(ptr) }.to_string()
}
