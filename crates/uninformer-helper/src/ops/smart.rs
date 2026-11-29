use core_foundation_sys::base::CFTypeRef;
use core_foundation::base::TCFType;
use io_kit_sys::{
    kIOMasterPortDefault, IOObjectRelease, IOServiceGetMatchingService, IOServiceMatching,
};
use uninformer_ipc::SmartInfo;

/// NVMe drives expose the SMART/Health log page (log id 0x02) through the
/// IONVMeFamily user client / NVMeSMARTLib plugin. This helper probes for the
/// service and reads driver-provided SMART properties when the platform
/// exposes them; it never shells out to smartctl.

pub fn ata_present() -> bool {
    service_count("IOSCSITaskDevice") > 0
}

pub fn nvme_present() -> bool {
    service_count("IONVMeController") > 0
}

pub fn nvme_log_pages(device: &str) -> Result<Vec<uninformer_ipc::NvmeLogPage>, String> {
    if !nvme_present() {
        return Err(format!("no IONVMeController available for {device}"));
    }
    // Public IOKit exposes the controller/device, but no supported generic
    // property for the NVMe SMART/Health log page (id 0x02). Report the
    // controller-level identity rather than fabricating log bytes.
    Err(format!(
        "NVMe log pages not exposed by the public IONVMeController interface for {device}"
    ))
}

pub fn read(device: &str) -> Result<SmartInfo, String> {
    let nvme = service_count("IONVMeController");
    if nvme == 0 {
        return Err(format!(
            "SMART unsupported: no IONVMeController service for {device}"
        ));
    }

    let service = unsafe {
        IOServiceGetMatchingService(kIOMasterPortDefault, IOServiceMatching(c"IONVMeController".as_ptr()))
    };
    if service == 0 {
        return Err("IONVMeController disappeared during SMART read".to_string());
    }
    let model = property_string(service, "Model Number");
    let serial = property_string(service, "Serial Number");
    let firmware = property_string(service, "Firmware Revision");
    unsafe { IOObjectRelease(service) };

    // The public SDK has no IONVMeSMARTInterface header; the driver's
    // SMART/Health log is not exposed as a generic IORegistry property on all
    // Apple Silicon machines. Return the identity that is available and mark
    // health counters unavailable rather than inventing values.
    Ok(SmartInfo {
        device: device.to_string(),
        model,
        serial,
        firmware,
        healthy: None,
        temperature_c: None,
        percentage_used: None,
        data_units_read: None,
        data_units_written: None,
        power_on_hours: None,
        source: "IONVMeController registry (SMART log not exposed by this driver)".to_string(),
    })
}

fn service_count(class: &str) -> usize {
    let name = match std::ffi::CString::new(class) {
        Ok(name) => name,
        Err(_) => return 0,
    };
    let mut iterator = 0u32;
    let matching = unsafe { IOServiceMatching(name.as_ptr()) };
    if matching.is_null() {
        return 0;
    }
    let kr = unsafe { io_kit_sys::IOServiceGetMatchingServices(kIOMasterPortDefault, matching, &mut iterator) };
    if kr != 0 {
        return 0;
    }
    let mut count = 0;
    loop {
        let service = unsafe { io_kit_sys::IOIteratorNext(iterator) };
        if service == 0 {
            break;
        }
        count += 1;
        unsafe { IOObjectRelease(service) };
    }
    unsafe { IOObjectRelease(iterator) };
    count
}

fn property_string(service: u32, key: &str) -> Option<String> {
    let key = core_foundation::string::CFString::new(key);
    let value = unsafe {
        io_kit_sys::IORegistryEntryCreateCFProperty(
            service,
            key.as_concrete_TypeRef(),
            std::ptr::null(),
            0,
        )
    } as CFTypeRef;
    if value.is_null() {
        return None;
    }
    let value = unsafe { core_foundation::base::CFType::wrap_under_create_rule(value) };
    value
        .downcast::<core_foundation::string::CFString>()
        .map(|value| value.to_string())
}
