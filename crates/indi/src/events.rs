//! Devices coming and going, queued as the server reports them.

use postvorta_model::{DeviceEvent, DeviceEvents};
use tokio::sync::mpsc::UnboundedReceiver;

/// One connection's device events, from [`Client::device_events`].
///
/// [`Client::device_events`]: crate::Client::device_events
pub struct DeviceWatch {
    events: UnboundedReceiver<DeviceEvent>,
}

impl DeviceWatch {
    pub(crate) fn new(events: UnboundedReceiver<DeviceEvent>) -> Self {
        Self { events }
    }
}

impl DeviceEvents for DeviceWatch {
    async fn next_event(&mut self) -> DeviceEvent {
        self.events
            .recv()
            .await
            .unwrap_or_else(|| DeviceEvent::Lost {
                reason: "no more events from this connection".to_string(),
            })
    }
}
