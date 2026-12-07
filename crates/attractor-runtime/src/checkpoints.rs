use attractor_core::CheckpointState;

pub fn normalize_checkpoint_for_write(checkpoint: &CheckpointState) -> CheckpointState {
    let mut normalized = checkpoint.clone();
    if normalized.timestamp.trim().is_empty() {
        normalized.timestamp = crate::events::utc_timestamp();
    }
    normalized
}
