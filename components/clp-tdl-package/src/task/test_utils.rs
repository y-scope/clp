//! Shared helpers for task unit tests.

use std::cell::RefCell;

use serde::Deserialize;
use spider_core::types::id::JobId;
use spider_core::types::id::ResourceGroupId;
use spider_core::types::id::TaskId;
use spider_core::types::io::TaskInputsSerializer;
use spider_tdl::Task;
use spider_tdl::TaskContext;
use spider_tdl::TaskHandler;
use spider_tdl::TaskHandlerImpl;
use spider_tdl::TdlError;

/// Creates a task context without graph outputs by executing a task that captures its context.
///
/// # Returns
///
/// The task context of `task_id`.
///
/// # Panics
///
/// Panics if:
///
/// * The context can't be created or serialized.
/// * The capturing task fails or doesn't capture its context.
pub(super) fn task_context(task_id: TaskId) -> TaskContext {
    let raw_ctx = rmp_serde::to_vec(
        &spider_core::task::TaskContext::new(
            JobId::random(),
            task_id,
            1,
            ResourceGroupId::random(),
            None,
        )
        .expect("a task context without graph outputs is valid for a non-commit task"),
    )
    .expect("failed to serialize the task context");
    TaskHandlerImpl::<CaptureTaskContext>::new()
        .execute_raw(&raw_ctx, &TaskInputsSerializer::new().release())
        .expect("the capturing task should succeed");
    CAPTURED_TASK_CONTEXT
        .with(|captured| captured.borrow_mut().take())
        .expect("the capturing task should capture its context")
}

thread_local! {
    static CAPTURED_TASK_CONTEXT: RefCell<Option<TaskContext>> = const { RefCell::new(None) };
}

#[derive(Deserialize)]
struct CaptureTaskContextParams {}

/// A task that stores its context in [`CAPTURED_TASK_CONTEXT`].
struct CaptureTaskContext;

impl Task for CaptureTaskContext {
    type Params = CaptureTaskContextParams;
    type Return = ();

    const NAME: &'static str = "test::capture_task_context";

    fn execute(ctx: TaskContext, _params: Self::Params) -> Result<Self::Return, TdlError> {
        CAPTURED_TASK_CONTEXT.with(|captured| *captured.borrow_mut() = Some(ctx));
        Ok(())
    }
}
