pub mod baseband_reboot;
pub mod consume_data;
pub mod device_reboot;
pub mod dial_call;
pub mod dial_outcome;
pub mod send_sms;
pub mod script;

use crate::services::automation::traits::AutomationTaskHandler;
use std::collections::HashMap;
use std::sync::Arc;

pub struct TaskRegistry {
    handlers: HashMap<&'static str, Arc<dyn AutomationTaskHandler>>,
}

impl TaskRegistry {
    pub fn new() -> Self {
        let mut handlers = HashMap::new();

        let h1 = Arc::new(baseband_reboot::BasebandRebootHandler) as Arc<dyn AutomationTaskHandler>;
        handlers.insert(h1.task_type(), h1);

        let h2 = Arc::new(device_reboot::DeviceRebootHandler) as Arc<dyn AutomationTaskHandler>;
        handlers.insert(h2.task_type(), h2);

        let h3 = Arc::new(send_sms::SendSmsHandler) as Arc<dyn AutomationTaskHandler>;
        handlers.insert(h3.task_type(), h3);

        let h4 = Arc::new(consume_data::ConsumeDataHandler) as Arc<dyn AutomationTaskHandler>;
        handlers.insert(h4.task_type(), h4);

        let h5 = Arc::new(dial_call::DialCallHandler) as Arc<dyn AutomationTaskHandler>;
        handlers.insert(h5.task_type(), h5);

        let script = Arc::new(script::ScriptHandler) as Arc<dyn AutomationTaskHandler>;
        handlers.insert(script.task_type(), script);

        Self { handlers }
    }

    pub fn get(&self, task_type: &str) -> Option<Arc<dyn AutomationTaskHandler>> {
        self.handlers.get(task_type).cloned()
    }
}
