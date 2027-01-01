//! Compiling two pipelines at the same time.

/// Run two tasks and return both results.
///
/// Where there are threads, the second task gets its own thread. The window waits for
/// the pipelines, and a backend compiles each of them on a single thread.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn side_by_side<A, B: Send>(a: impl Fn() -> A, b: impl Fn() -> B + Sync) -> (A, B) {
    std::thread::scope(|scope| {
        let b_thread = std::thread::Builder::new()
            .name("egui-wgpu pipeline".to_owned())
            .spawn_scoped(scope, &b);
        let a = a();
        (a, finish(b_thread, &b))
    })
}

#[cfg(target_arch = "wasm32")]
pub(super) fn side_by_side<A, B>(a: impl Fn() -> A, b: impl Fn() -> B) -> (A, B) {
    (a(), b())
}

/// The result of a thread, or of `task` if there was no thread to be had.
#[cfg(not(target_arch = "wasm32"))]
fn finish<T>(
    thread: std::io::Result<std::thread::ScopedJoinHandle<'_, T>>,
    task: impl Fn() -> T,
) -> T {
    match thread {
        Ok(thread) => thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
        Err(_) => task(),
    }
}

#[cfg(test)]
mod tests {
    use super::side_by_side;

    #[test]
    fn each_result_belongs_to_its_task() {
        let text = String::from("borrowed");
        let result = side_by_side(
            || text.len(),
            || std::thread::current().name().map(str::to_owned),
        );
        assert_eq!(result.0, 8);
        assert_eq!(result.1.as_deref(), Some("egui-wgpu pipeline"));
    }

    #[test]
    #[should_panic(expected = "driver")]
    fn a_panic_reaches_the_caller() {
        side_by_side(|| (), || panic!("driver"));
    }
}
