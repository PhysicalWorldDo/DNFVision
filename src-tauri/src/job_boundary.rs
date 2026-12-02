pub fn run_caught<T>(task: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(task)).map_err(|payload| {
        let detail = payload.downcast_ref::<&str>().copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("unknown decoder panic");
        format!("素材任务异常结束：{detail}。请重启程序后重试；未完成的事务会回滚。")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn import_panic_becomes_a_finished_error_instead_of_stranding_the_job() {
        let result = run_caught(|| panic!("synthetic decoder panic"));
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("synthetic decoder panic"));
    }

    #[test]
    fn successful_task_keeps_its_result() {
        assert_eq!(run_caught(|| 42).unwrap(), 42);
    }
}
