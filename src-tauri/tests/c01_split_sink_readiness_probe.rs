//! C01 调度实验：复现先校验、再通过 SplitSink 发送时的就绪空窗。
//! 此文件不调用私有生产发送路径；生产回归测试需要可注入底层 sink 的测试缝。
//! 这些探针默认忽略，因为它们自行构造 ControlledSocket 而不调用生产发送路径，不能证明该风险已修复。
use futures::{task::noop_waker, Sink, SinkExt, Stream, StreamExt};
use std::{
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};

#[derive(Default)]
struct State {
    ready: bool,
    writes: Vec<&'static str>,
    generation: u64,
    projection_valid: bool,
}

struct ControlledSocket(Arc<Mutex<State>>);

impl Stream for ControlledSocket {
    type Item = ();
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<()>> {
        Poll::Pending
    }
}

impl Sink<&'static str> for ControlledSocket {
    type Error = ();
    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
        if self.0.lock().unwrap().ready {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }
    fn start_send(self: Pin<&mut Self>, item: &'static str) -> Result<(), ()> {
        self.0.lock().unwrap().writes.push(item);
        Ok(())
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
        Poll::Ready(Ok(()))
    }
}

fn assert_no_write_after_invalidation(frame: &'static str) {
    let state = Arc::new(Mutex::new(State {
        generation: 1,
        projection_valid: true,
        ..State::default()
    }));
    let (mut sink, _stream) = ControlledSocket(state.clone()).split();
    // 模拟生产发送路径：校验发生在 sink.send 的 await 之前。
    {
        let state = state.lock().unwrap();
        assert_eq!(state.generation, 1);
        assert!(state.projection_valid);
    }
    let mut send = std::pin::pin!(sink.send(frame));
    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);
    assert!(send.as_mut().poll(&mut cx).is_pending());
    assert!(state.lock().unwrap().writes.is_empty());
    {
        let mut state = state.lock().unwrap();
        if frame == "stop" {
            state.generation = 2;
        } else {
            state.projection_valid = false;
        }
        state.ready = true;
    }
    assert!(send.as_mut().poll(&mut cx).is_ready());
    assert!(
        state.lock().unwrap().writes.is_empty(),
        "失效后底层 socket 仍开始写入 {frame}"
    );
}

use std::future::Future;

#[test]
#[ignore = "design probe only: constructs its own ControlledSocket and never calls the production send path; needs an injectable-sink test seam (not authorized in this batch)"]
fn generation_change_while_socket_waits_must_not_write_old_stop() {
    assert_no_write_after_invalidation("stop");
}

#[test]
#[ignore = "design probe only: constructs its own ControlledSocket and never calls the production send path; needs an injectable-sink test seam (not authorized in this batch)"]
fn projection_invalidation_while_socket_waits_must_not_write_old_send() {
    assert_no_write_after_invalidation("send");
}
