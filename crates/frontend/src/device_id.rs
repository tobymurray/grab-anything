/// Device ID management for mutation tracking
///
/// Each client needs a stable device_id to ensure proper mutation ordering
/// across multiple devices in the unified mutation system.
use uuid::Uuid;

/// Get or create a stable device ID stored in localStorage
/// This ensures the same device always uses the same ID across sessions
pub fn get_or_create_device_id() -> String {
    if let Some(window) = web_sys::window()
        && let Ok(Some(storage)) = window.local_storage()
    {
        // Try to get existing device_id
        if let Ok(Some(device_id)) = storage.get_item("device_id") {
            return device_id;
        }

        // Create new device_id
        let device_id = Uuid::now_v7().to_string();
        let _ = storage.set_item("device_id", &device_id);
        return device_id;
    }

    // Fallback: generate a new UUID (won't persist, but better than nothing)
    Uuid::now_v7().to_string()
}
