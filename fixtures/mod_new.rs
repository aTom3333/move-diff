fn config_default_timeout() -> Duration {
    Duration::from_secs(30)
}

fn config_user_agent() -> &'static str {
    "move-diff/0.1"
}

fn config_buffer_size() -> usize {
    16384
}
