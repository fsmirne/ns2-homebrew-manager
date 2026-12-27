use crate::models::{
    LibraryState, MtpDeviceInfo, MtpEntry, MtpStorageInfo, ProgressEvent, SyncSummary,
};
use anyhow::{anyhow, Context, Result};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use tokio::sync::broadcast;
use walkdir::WalkDir;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Devices::PortableDevices::{
    IPortableDevice, IPortableDeviceContent, IPortableDeviceKeyCollection, IPortableDeviceManager,
    IPortableDeviceProperties, IPortableDevicePropVariantCollection, IPortableDeviceValues,
    PortableDeviceFTM, PortableDeviceKeyCollection, PortableDeviceManager,
    PortableDevicePropVariantCollection, PortableDeviceValues,
    PORTABLE_DEVICE_DELETE_NO_RECURSION, WPD_CLIENT_MAJOR_VERSION, WPD_CLIENT_MINOR_VERSION,
    WPD_CLIENT_NAME, WPD_CLIENT_REVISION, WPD_CONTENT_TYPE_FOLDER,
    WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT, WPD_CONTENT_TYPE_GENERIC_FILE, WPD_DEVICE_OBJECT_ID,
    WPD_FUNCTIONAL_CATEGORY_STORAGE, WPD_FUNCTIONAL_OBJECT_CATEGORY, WPD_OBJECT_CONTENT_TYPE,
    WPD_OBJECT_FORMAT, WPD_OBJECT_FORMAT_PROPERTIES_ONLY, WPD_OBJECT_FORMAT_UNSPECIFIED,
    WPD_OBJECT_NAME,
    WPD_OBJECT_ORIGINAL_FILE_NAME, WPD_OBJECT_PARENT_ID, WPD_OBJECT_SIZE, WPD_STORAGE_CAPACITY,
    WPD_STORAGE_FREE_SPACE_IN_BYTES,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IStream, CLSCTX_INPROC_SERVER,
    COINIT_MULTITHREADED, STGC_DEFAULT,
};
use windows::core::PROPVARIANT;
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            should_uninit: hr.is_ok(),
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn pwstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    p.to_string().unwrap_or_default()
}

fn create_client_info() -> Result<IPortableDeviceValues> {
    unsafe {
        let info: IPortableDeviceValues =
            CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)?;
        let name = to_wide("NS2 Homebrew Manager");
        info.SetStringValue(&WPD_CLIENT_NAME, PCWSTR(name.as_ptr()))?;
        info.SetUnsignedIntegerValue(&WPD_CLIENT_MAJOR_VERSION, 1)?;
        info.SetUnsignedIntegerValue(&WPD_CLIENT_MINOR_VERSION, 0)?;
        info.SetUnsignedIntegerValue(&WPD_CLIENT_REVISION, 0)?;
        Ok(info)
    }
}

fn open_device(device_id: &str) -> Result<IPortableDevice> {
    unsafe {
        let device: IPortableDevice =
            CoCreateInstance(&PortableDeviceFTM, None, CLSCTX_INPROC_SERVER)?;
        let client_info = create_client_info()?;
        let dev_id_w = to_wide(device_id);
        device
            .Open(PCWSTR(dev_id_w.as_ptr()), &client_info)
            .with_context(|| format!("Failed to open MTP device {}", device_id))?;
        Ok(device)
    }
}

fn get_string_prop(props: &IPortableDeviceValues, key: &PROPERTYKEY) -> String {
    unsafe {
        match props.GetStringValue(key) {
            Ok(pw) => {
                let s = pwstr_to_string(pw);
                CoTaskMemFree(Some(pw.0 as *const _));
                s
            }
            Err(_) => String::new(),
        }
    }
}

fn get_u64_prop(props: &IPortableDeviceValues, key: &PROPERTYKEY) -> u64 {
    unsafe { props.GetUnsignedLargeIntegerValue(key).unwrap_or(0) }
}

fn enumerate_child_ids(content: &IPortableDeviceContent, parent_id: &str) -> Result<Vec<String>> {
    unsafe {
        let parent_w = to_wide(parent_id);
        let enum_ids = content.EnumObjects(0, PCWSTR(parent_w.as_ptr()), None)?;
        let mut out = Vec::new();
        loop {
            let mut batch = [PWSTR::null(); 32];
            let mut fetched = 0u32;
            let hr = enum_ids.Next(&mut batch, &mut fetched);
            for pw in batch.iter().take(fetched as usize) {
                let s = pwstr_to_string(*pw);
                CoTaskMemFree(Some(pw.0 as *const _));
                if !s.is_empty() {
                    out.push(s);
                }
            }
            if fetched == 0 || hr.is_err() {
                break;
            }
        }
        Ok(out)
    }
}

fn get_object_entry(props_iface: &IPortableDeviceProperties, obj_id: &str) -> Result<MtpEntry> {
    unsafe {
        let keys: IPortableDeviceKeyCollection =
            CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)?;
        keys.Add(&WPD_OBJECT_NAME)?;
        keys.Add(&WPD_OBJECT_ORIGINAL_FILE_NAME)?;
        keys.Add(&WPD_OBJECT_CONTENT_TYPE)?;
        keys.Add(&WPD_OBJECT_SIZE)?;

        let id_w = to_wide(obj_id);
        let vals = props_iface.GetValues(PCWSTR(id_w.as_ptr()), &keys)?;
        let mut name = get_string_prop(&vals, &WPD_OBJECT_ORIGINAL_FILE_NAME);
        if name.is_empty() {
            name = get_string_prop(&vals, &WPD_OBJECT_NAME);
        }
        let ctype = vals.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE).ok();
        let is_dir = matches!(
            ctype,
            Some(g) if g == WPD_CONTENT_TYPE_FOLDER || g == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT
        );
        let size = get_u64_prop(&vals, &WPD_OBJECT_SIZE);
        Ok(MtpEntry {
            id: obj_id.to_string(),
            name,
            is_dir,
            size,
        })
    }
}

fn get_storages(device: &IPortableDevice) -> Result<Vec<MtpStorageInfo>> {
    unsafe {
        let content = device.Content()?;
        let props_iface = content.Properties()?;
        let root_id = pwstr_to_string(PWSTR(WPD_DEVICE_OBJECT_ID.as_ptr() as *mut u16));
        let children = enumerate_child_ids(&content, &root_id)?;

        let keys: IPortableDeviceKeyCollection =
            CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)?;
        keys.Add(&WPD_OBJECT_NAME)?;
        keys.Add(&WPD_OBJECT_CONTENT_TYPE)?;
        keys.Add(&WPD_FUNCTIONAL_OBJECT_CATEGORY)?;
        keys.Add(&WPD_STORAGE_CAPACITY)?;
        keys.Add(&WPD_STORAGE_FREE_SPACE_IN_BYTES)?;

        let mut storages = Vec::new();
        for cid in children {
            let cid_w = to_wide(&cid);
            if let Ok(vals) = props_iface.GetValues(PCWSTR(cid_w.as_ptr()), &keys) {
                let is_storage = vals
                    .GetGuidValue(&WPD_FUNCTIONAL_OBJECT_CATEGORY)
                    .map(|g| g == WPD_FUNCTIONAL_CATEGORY_STORAGE)
                    .unwrap_or(false)
                    || vals
                        .GetGuidValue(&WPD_OBJECT_CONTENT_TYPE)
                        .map(|g| g == WPD_CONTENT_TYPE_FUNCTIONAL_OBJECT)
                        .unwrap_or(false);
                if is_storage {
                    let name = get_string_prop(&vals, &WPD_OBJECT_NAME);
                    let total_bytes = get_u64_prop(&vals, &WPD_STORAGE_CAPACITY);
                    let free_bytes = get_u64_prop(&vals, &WPD_STORAGE_FREE_SPACE_IN_BYTES);
                    storages.push(MtpStorageInfo {
                        id: cid,
                        name: if name.is_empty() {
                            "Storage".to_string()
                        } else {
                            name
                        },
                        free_bytes,
                        total_bytes,
                    });
                }
            }
        }
        Ok(storages)
    }
}

pub fn list_devices() -> Result<Vec<MtpDeviceInfo>> {
    let _com = ComGuard::init();
    unsafe {
        let mgr: IPortableDeviceManager =
            CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER)?;
        let _ = mgr.RefreshDeviceList();

        let mut count = 0u32;
        mgr.GetDevices(std::ptr::null_mut(), &mut count)?;
        if count == 0 {
            return Ok(Vec::new());
        }

        let mut raw_ids = vec![PWSTR::null(); count as usize];
        mgr.GetDevices(raw_ids.as_mut_ptr(), &mut count)?;

        let mut devices = Vec::new();
        for pw in raw_ids.into_iter().take(count as usize) {
            let dev_id = pwstr_to_string(pw);
            CoTaskMemFree(Some(pw.0 as *const _));
            if dev_id.is_empty() {
                continue;
            }
            // WPD also enumerates regular mounted Windows drives / mass-storage volumes
            // via the WPD File System Driver (`\\?\swd#wpdbusenum#...`, `usbstor#`, `storage#volume`).
            // Exclude those here since they belong in the SD Card Sync panel, not MTP.
            let dev_id_lower = dev_id.to_lowercase();
            if dev_id_lower.contains("swd#wpdbusenum")
                || dev_id_lower.contains("usbstor#")
                || dev_id_lower.contains("storage#volume")
                || dev_id_lower.starts_with(r"\\?\volume")
                || dev_id_lower.contains("umb#2&")
            {
                continue;
            }
            let dev_id_w = to_wide(&dev_id);

            let friendly = {
                let mut len = 0u32;
                let _ = mgr.GetDeviceFriendlyName(PCWSTR(dev_id_w.as_ptr()), PWSTR::null(), &mut len);
                if len > 0 {
                    let mut buf = vec![0u16; len as usize];
                    if mgr
                        .GetDeviceFriendlyName(PCWSTR(dev_id_w.as_ptr()), PWSTR(buf.as_mut_ptr()), &mut len)
                        .is_ok()
                    {
                        String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string()
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                }
            };

            let manufacturer = {
                let mut len = 0u32;
                let _ = mgr.GetDeviceManufacturer(PCWSTR(dev_id_w.as_ptr()), PWSTR::null(), &mut len);
                if len > 0 {
                    let mut buf = vec![0u16; len as usize];
                    if mgr
                        .GetDeviceManufacturer(PCWSTR(dev_id_w.as_ptr()), PWSTR(buf.as_mut_ptr()), &mut len)
                        .is_ok()
                    {
                        String::from_utf16_lossy(&buf).trim_end_matches('\0').to_string()
                    } else {
                        String::new()
                    }
                } else {
                    String::new()
                }
            };

            let storages = open_device(&dev_id)
                .and_then(|d| get_storages(&d))
                .unwrap_or_default();

            devices.push(MtpDeviceInfo {
                id: dev_id,
                name: if friendly.is_empty() {
                    "MTP Device".to_string()
                } else {
                    friendly
                },
                manufacturer,
                storages,
            });
        }
        Ok(devices)
    }
}

pub fn list_children(device_id: &str, parent_id: &str) -> Result<Vec<MtpEntry>> {
    let _com = ComGuard::init();
    let device = open_device(device_id)?;
    unsafe {
        let content = device.Content()?;
        let props_iface = content.Properties()?;
        let ids = enumerate_child_ids(&content, parent_id)?;
        let mut entries = Vec::new();
        for id in ids {
            if let Ok(e) = get_object_entry(&props_iface, &id) {
                entries.push(e);
            }
        }
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(entries)
    }
}

fn create_mtp_folder(content: &IPortableDeviceContent, parent_id: &str, name: &str) -> Result<String> {
    unsafe {
        let vals: IPortableDeviceValues =
            CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)?;
        let parent_w = to_wide(parent_id);
        let name_w = to_wide(name);
        vals.SetStringValue(&WPD_OBJECT_PARENT_ID, PCWSTR(parent_w.as_ptr()))?;
        vals.SetStringValue(&WPD_OBJECT_NAME, PCWSTR(name_w.as_ptr()))?;
        vals.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, PCWSTR(name_w.as_ptr()))?;
        vals.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_FOLDER)?;
        vals.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_PROPERTIES_ONLY)?;

        let mut new_id = PWSTR::null();
        content.CreateObjectWithPropertiesOnly(&vals, &mut new_id)?;
        let s = pwstr_to_string(new_id);
        CoTaskMemFree(Some(new_id.0 as *const _));
        Ok(s)
    }
}

fn delete_mtp_object(content: &IPortableDeviceContent, obj_id: &str) -> Result<()> {
    unsafe {
        let coll: IPortableDevicePropVariantCollection = CoCreateInstance(
            &PortableDevicePropVariantCollection,
            None,
            CLSCTX_INPROC_SERVER,
        )?;
        let pv = PROPVARIANT::from(obj_id);
        coll.Add(&pv)?;
        content.Delete(PORTABLE_DEVICE_DELETE_NO_RECURSION.0 as u32, &coll, std::ptr::null_mut())?;
        Ok(())
    }
}

fn upload_mtp_file(
    content: &IPortableDeviceContent,
    parent_id: &str,
    filename: &str,
    local_path: &Path,
) -> Result<u64> {
    let meta = fs::metadata(local_path)?;
    let size = meta.len();
    unsafe {
        let vals: IPortableDeviceValues =
            CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)?;
        let parent_w = to_wide(parent_id);
        let name_w = to_wide(filename);
        vals.SetStringValue(&WPD_OBJECT_PARENT_ID, PCWSTR(parent_w.as_ptr()))?;
        vals.SetStringValue(&WPD_OBJECT_NAME, PCWSTR(name_w.as_ptr()))?;
        vals.SetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME, PCWSTR(name_w.as_ptr()))?;
        vals.SetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE, size)?;
        vals.SetGuidValue(&WPD_OBJECT_CONTENT_TYPE, &WPD_CONTENT_TYPE_GENERIC_FILE)?;
        vals.SetGuidValue(&WPD_OBJECT_FORMAT, &WPD_OBJECT_FORMAT_UNSPECIFIED)?;

        let mut stream: Option<IStream> = None;
        let mut optimal_buf = 0u32;
        content.CreateObjectWithPropertiesAndData(
            &vals,
            &mut stream,
            &mut optimal_buf,
            std::ptr::null_mut(),
        )?;
        let stream = stream.ok_or_else(|| anyhow!("MTP device returned null write stream"))?;
        let chunk_size = (optimal_buf as usize).clamp(65536, 4 * 1024 * 1024);

        let mut f = File::open(local_path)?;
        let mut buf = vec![0u8; chunk_size];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            let mut written = 0u32;
            stream
                .Write(buf.as_ptr() as *const _, n as u32, Some(&mut written))
                .ok()
                .context("MTP IStream::Write failed")?;
        }
        stream.Commit(STGC_DEFAULT)?;
        Ok(size)
    }
}

struct MtpDirCache {
    /// Maps lowercase relative path (e.g. "switch/jksv-ns2") -> MTP object ID
    dir_ids: HashMap<String, String>,
    /// Maps parent MTP object ID -> map of lowercase child name -> MtpEntry
    children: HashMap<String, HashMap<String, MtpEntry>>,
}

impl MtpDirCache {
    fn new(storage_id: &str) -> Self {
        let mut dir_ids = HashMap::new();
        dir_ids.insert(String::new(), storage_id.to_string());
        Self {
            dir_ids,
            children: HashMap::new(),
        }
    }

    fn get_children<'a>(
        &'a mut self,
        content: &IPortableDeviceContent,
        props: &IPortableDeviceProperties,
        parent_id: &str,
    ) -> Result<&'a HashMap<String, MtpEntry>> {
        if !self.children.contains_key(parent_id) {
            let ids = enumerate_child_ids(content, parent_id)?;
            let mut map = HashMap::new();
            for id in ids {
                if let Ok(entry) = get_object_entry(props, &id) {
                    map.insert(entry.name.to_lowercase(), entry);
                }
            }
            self.children.insert(parent_id.to_string(), map);
        }
        Ok(self.children.get(parent_id).unwrap())
    }

    fn ensure_dir(
        &mut self,
        content: &IPortableDeviceContent,
        props: &IPortableDeviceProperties,
        rel_dir: &Path,
        dry_run: bool,
    ) -> Result<String> {
        let mut cur_rel = String::new();
        let mut cur_id = self.dir_ids.get("").unwrap().clone();

        for comp in rel_dir.components() {
            let part = comp.as_os_str().to_string_lossy().to_string();
            if part.is_empty() || part == "." {
                continue;
            }
            let next_rel = if cur_rel.is_empty() {
                part.to_lowercase()
            } else {
                format!("{}/{}", cur_rel, part.to_lowercase())
            };
            if let Some(existing) = self.dir_ids.get(&next_rel) {
                cur_id = existing.clone();
                cur_rel = next_rel;
                continue;
            }

            let found_id = if cur_id.starts_with("__dry_run__") {
                None
            } else {
                let kids = self.get_children(content, props, &cur_id)?;
                kids.get(&part.to_lowercase()).filter(|e| e.is_dir).map(|e| e.id.clone())
            };

            let next_id = if let Some(id) = found_id {
                id
            } else if dry_run {
                format!("__dry_run__{}", next_rel)
            } else {
                let created = create_mtp_folder(content, &cur_id, &part)?;
                if let Some(kids) = self.children.get_mut(&cur_id) {
                    kids.insert(
                        part.to_lowercase(),
                        MtpEntry {
                            id: created.clone(),
                            name: part.clone(),
                            is_dir: true,
                            size: 0,
                        },
                    );
                }
                created
            };

            self.dir_ids.insert(next_rel.clone(), next_id.clone());
            cur_id = next_id;
            cur_rel = next_rel;
        }
        Ok(cur_id)
    }

    fn find_object_by_rel(
        &mut self,
        content: &IPortableDeviceContent,
        props: &IPortableDeviceProperties,
        rel: &str,
    ) -> Option<String> {
        let p = Path::new(rel);
        let parent = p.parent().unwrap_or(Path::new(""));
        let fname = p.file_name()?.to_string_lossy().to_lowercase();
        let mut cur_id = self.dir_ids.get("").unwrap().clone();
        for comp in parent.components() {
            let part = comp.as_os_str().to_string_lossy().to_lowercase();
            if part.is_empty() || part == "." {
                continue;
            }
            let kids = self.get_children(content, props, &cur_id).ok()?;
            cur_id = kids.get(&part).filter(|e| e.is_dir)?.id.clone();
        }
        let kids = self.get_children(content, props, &cur_id).ok()?;
        kids.get(&fname).map(|e| e.id.clone())
    }
}

pub fn sync_to_mtp(
    device_id: &str,
    storage_id: &str,
    sd_root: &Path,
    state: &LibraryState,
    prune_uninstalled: bool,
    dry_run: bool,
    tx: &broadcast::Sender<ProgressEvent>,
) -> Result<SyncSummary> {
    let _com = ComGuard::init();
    let device = open_device(device_id)?;
    let content = unsafe { device.Content()? };
    let props = unsafe { content.Properties()? };

    let mut files_to_sync: Vec<(PathBuf, PathBuf)> = Vec::new();
    if sd_root.exists() {
        for entry in WalkDir::new(sd_root).into_iter().filter_map(|e| e.ok()) {
            if entry.file_type().is_file() {
                if let Ok(rel) = entry.path().strip_prefix(sd_root) {
                    files_to_sync.push((entry.path().to_path_buf(), rel.to_path_buf()));
                }
            }
        }
    }

    let total = files_to_sync.len();
    let mut cache = MtpDirCache::new(storage_id);
    let mut copied = 0usize;
    let mut skipped = 0usize;
    let mut deleted = 0usize;
    let mut bytes_transferred = 0u64;
    let mut errors = Vec::new();

    for (idx, (src, rel)) in files_to_sync.iter().enumerate() {
        let rel_unix = rel.to_string_lossy().replace('\\', "/");
        let parent_rel = rel.parent().unwrap_or(Path::new(""));
        let Some(filename) = rel.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let local_size = fs::metadata(src).map(|m| m.len()).unwrap_or(0);

        let parent_id = match cache.ensure_dir(&content, &props, parent_rel, dry_run) {
            Ok(id) => id,
            Err(e) => {
                errors.push(format!("mkdir {}: {}", parent_rel.display(), e));
                continue;
            }
        };

        let existing = if parent_id.starts_with("__dry_run__") {
            None
        } else {
            cache
                .get_children(&content, &props, &parent_id)
                .ok()
                .and_then(|kids| kids.get(&filename.to_lowercase()).cloned())
        };

        if let Some(ref ex) = existing {
            if !ex.is_dir && ex.size == local_size {
                skipped += 1;
                continue;
            }
        }

        let _ = tx.send(ProgressEvent {
            kind: "sync_mtp".to_string(),
            message: format!(
                "{} {}",
                if dry_run { "[dry-run] Would transfer" } else { "Transferring via MTP" },
                rel_unix
            ),
            current: Some(idx + 1),
            total: Some(total),
        });

        if !dry_run {
            if let Some(ref ex) = existing {
                if let Err(e) = delete_mtp_object(&content, &ex.id) {
                    errors.push(format!("replace-delete {}: {}", rel_unix, e));
                    continue;
                }
            }
            match upload_mtp_file(&content, &parent_id, filename, src) {
                Ok(sz) => {
                    bytes_transferred += sz;
                    copied += 1;
                }
                Err(e) => {
                    errors.push(format!("upload {}: {}", rel_unix, e));
                }
            }
        } else {
            bytes_transferred += local_size;
            copied += 1;
        }
    }

    if prune_uninstalled {
        for rel in &state.deleted_files {
            if let Some(obj_id) = cache.find_object_by_rel(&content, &props, rel) {
                let _ = tx.send(ProgressEvent {
                    kind: "sync_mtp".to_string(),
                    message: format!(
                        "{} {}",
                        if dry_run { "[dry-run] Would remove" } else { "Removing via MTP" },
                        rel
                    ),
                    current: None,
                    total: None,
                });
                if !dry_run {
                    if let Err(e) = delete_mtp_object(&content, &obj_id) {
                        errors.push(format!("delete {}: {}", rel, e));
                        continue;
                    }
                }
                deleted += 1;
            }
        }
    }

    let err_suffix = if errors.is_empty() {
        String::new()
    } else {
        format!(", {} errors", errors.len())
    };
    let _ = tx.send(ProgressEvent {
        kind: "sync_done".to_string(),
        message: format!(
            "MTP Sync complete: {} transferred, {} unchanged, {} removed{}",
            copied, skipped, deleted, err_suffix
        ),
        current: Some(total),
        total: Some(total),
    });

    Ok(SyncSummary {
        target: format!("MTP ({})", storage_id),
        mode: "mtp".to_string(),
        copied,
        skipped,
        deleted,
        bytes_transferred,
        errors,
        dry_run,
    })
}
