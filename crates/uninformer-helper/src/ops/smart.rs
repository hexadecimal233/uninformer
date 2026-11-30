use objc2_core_foundation::{CFDictionary, CFRetained, CFString};
use objc2_io_kit::{
    IOIteratorNext, IOObjectRelease, IORegistryEntryCreateCFProperty, IOServiceGetMatchingService,
    IOServiceGetMatchingServices, IOServiceMatching, io_object_t, kIOMainPortDefault,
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
        IOServiceGetMatchingService(
            kIOMainPortDefault,
            matching("IONVMeController"),
        )
    };
    let service = IoObject::new(service)
        .ok_or_else(|| "IONVMeController disappeared during SMART read".to_string())?;
    let model = property_string(service.get(), "Model Number");
    let serial = property_string(service.get(), "Serial Number");
    let firmware = property_string(service.get(), "Firmware Revision");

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

fn matching(class: &str) -> Option<CFRetained<CFDictionary>> {
    let name = std::ffi::CString::new(class).ok()?;
    let matching = unsafe { IOServiceMatching(name.as_ptr()) }?;
    // SAFETY: IOServiceGetMatchingServices consumes a CFDictionary; the
    // mutable dictionary returned by IOServiceMatching is toll-free bridged.
    Some(unsafe { CFRetained::cast_unchecked(matching) })
}

fn service_count(class: &str) -> usize {
    let mut iterator = 0u32;
    let kr = unsafe {
        IOServiceGetMatchingServices(kIOMainPortDefault, matching(class), &mut iterator)
    };
    if kr != 0 {
        return 0;
    }
    let iterator = match IoObject::new(iterator) {
        Some(iterator) => iterator,
        None => return 0,
    };
    let mut count = 0;
    loop {
        let service = IOIteratorNext(iterator.get());
        let Some(service) = IoObject::new(service) else {
            break;
        };
        count += 1;
        drop(service);
    }
    count
}

fn property_string(service: io_object_t, key: &str) -> Option<String> {
    let key = CFString::from_str(key);
    let value = unsafe {
        IORegistryEntryCreateCFProperty(service, Some(&key), None, 0)
    }?;
    value.downcast::<CFString>().ok().map(|value| value.to_string())
}

/// Owns an IOKit object handle (a Mach port), releasing it on drop.
struct IoObject(io_object_t);

impl IoObject {
    fn new(handle: io_object_t) -> Option<Self> {
        (handle != 0).then_some(Self(handle))
    }

    fn get(&self) -> io_object_t {
        self.0
    }
}

impl Drop for IoObject {
    fn drop(&mut self) {
        IOObjectRelease(self.0);
    }
}
