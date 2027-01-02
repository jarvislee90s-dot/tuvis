//! 只替换测试的程序预备与终端交接，准入、占位、回执核销和首句都走原实现。
use super::*;
use crate::services::opencode_native::lifecycle::delivery::Witness;
use std::sync::{mpsc, Arc};

pub(crate) struct OpeningProbe {
    pub witness: Witness,
    pub after_insert: bool,
    pub reached: Arc<tokio::sync::Notify>,
    pub release: mpsc::Receiver<()>,
    pub attempt: String,
}

impl OpeningProbe {
    pub(crate) fn open(
        self,
        session: &Session,
        service: &ServiceDescriptor,
        directory: &CreateDirectory,
        request: DeliveryRequest,
        spawner: &SpawnFn,
    ) -> Result<(RestoreFlow, Option<Confirmed>), String> {
        let Self {
            mut witness,
            after_insert,
            reached,
            release,
            attempt,
        } = self;
        assert!(request.attempt.as_deref() == Some(&attempt));
        witness.location = request.location.clone();
        let delivery = Arc::new(macos::Delivery::new(request.clone()));
        assert!(delivery.witness.set(witness).is_ok());
        delivery.baseline.set(Vec::new()).unwrap();
        let release = Mutex::new(release);
        let pause = || {
            reached.notify_one();
            release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(15))
                .expect("test did not release opening");
        };
        let deps = RestoreDeps {
            prepare: &|_| {
                if !after_insert {
                    pause();
                }
                Ok(crate::inject::resume::PreparedSpawn {
                    macos_payload: String::new(),
                    windows_payload: String::new(),
                    windows_argv: None,
                    effect_sig: "fixture".into(),
                    env_secret: None,
                })
            },
            execute: &|_, _, spawn, hook| {
                spawn(&crate::inject::resume::SpawnSpec::MacosApplescript {
                    script: "controlled-queue-fixture".into(),
                    focus_script: None,
                    env_secret: None,
                })?;
                hook.unwrap()();
                if after_insert {
                    pause();
                }
                Ok(())
            },
            spawner,
            observer: &production_restore_observer,
            baseline_snapshot: &|_| panic!("managed baseline required"),
            created_target: Some(CreatedRestoreTarget {
                delivery: Some(delivery),
                directory: directory.clone(),
                endpoint: service.endpoint.clone(),
                version: service.version.clone(),
                credential_hash: Sha256::digest(service.password.as_bytes()).into(),
            }),
            registration_source: &|| (None, Some(service.runtime.clone())),
            delivery_unknown: &|_| false,
        };
        let flow = restore_with_pending_in(
            session,
            &deps,
            false,
            &PENDINGS,
            observe_budget(),
            RESTORE_OBSERVE_POLL,
            0,
        )?;
        let window = macos::created_receipt(
            session,
            &request,
            service,
            directory,
            macos::ReceiptCheck::Initial,
        );
        Ok((flow, window))
    }
}

pub(crate) struct Cleanup(pub String);
impl Drop for Cleanup {
    fn drop(&mut self) {
        PENDINGS.lock().unwrap().retain(|_, p| {
            macos::delivery(p).and_then(|d| d.request.attempt.as_ref()) != Some(&self.0)
        });
        RESTORE_RECEIPTS
            .lock()
            .unwrap()
            .retain(|r| r.attempt != self.0);
    }
}
