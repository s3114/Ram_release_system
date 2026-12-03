use ramrelease_core::{
    run_memory_cleanup, AppPaths, Logger, PrivilegeProbe, Win32MemoryCleaner, Win32MemoryReader,
    Win32PrivilegeProbe,
};

fn main() {
    let elevated = Win32PrivilegeProbe.is_elevated().unwrap_or(false);
    let temp_dir = std::env::temp_dir().join("ramrelease_memory_check");
    let paths = AppPaths::new(temp_dir);
    let logger = Logger::new(paths.logs_dir());

    match run_memory_cleanup(true, &Win32MemoryReader, &Win32MemoryCleaner, &logger) {
        Ok(res) => {
            println!("elevated: {elevated}");
            match serde_json::to_string_pretty(&res) {
                Ok(json) => println!("{json}"),
                Err(err) => {
                    eprintln!("failed to serialize result: {err}");
                    std::process::exit(1);
                }
            }
        }
        Err(err) => {
            eprintln!(
                "memory_check failed (elevated={elevated}): {}",
                err.user_message()
            );
            std::process::exit(1);
        }
    }
}
