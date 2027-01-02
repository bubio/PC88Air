use std::path::PathBuf;

use pc88_app::storage::{MediaStorage, RomStorage};
use pc88_app::{AutomationConnection, RuntimeAutomation, RuntimeControl, Session};
use pc88_mcp::Handler;
use pc88_mcp::http::{Calls, Credentials, Loopback};

#[derive(Default)]
pub(crate) struct DesktopAutomation {
    control: RuntimeControl,
    credentials: Option<Credentials>,
    listening: Option<(Loopback, Calls)>,
    draining: Vec<Loopback>,
    restore_listening: bool,
    diagnostic: Option<String>,
    /// Requested port until the first bind, then the bound one, so listening
    /// resumes at the address the client already knows.
    port: u16,
}

impl DesktopAutomation {
    pub(crate) fn new(enabled: bool, port: u16) -> Self {
        let mut automation = Self::default();
        automation.port = port;
        if enabled {
            let result = Credentials::generate().and_then(|credentials| {
                automation.credentials = Some(credentials);
                automation.bind()
            });
            automation.diagnostic = result
                .err()
                .map(|error| format!("Cannot start local MCP: {error}"));
        }
        automation
    }

    fn bind(&mut self) -> std::io::Result<()> {
        if let Some(credentials) = &self.credentials {
            let listening =
                Loopback::bind_controlled(self.port, credentials, self.control.clone())?;
            self.port = listening.0.address().port();
            self.listening = Some(listening);
        }
        Ok(())
    }

    fn stop_listening(&mut self) {
        if let Some((mut server, mut calls)) = self.listening.take() {
            server.stop_accepting();
            while let Ok(call) = calls.try_recv() {
                call.cancel();
            }
            self.draining.push(server);
            self.restore_listening = true;
        }
    }
}

impl<S: RomStorage + MediaStorage> RuntimeAutomation<S> for DesktopAutomation {
    fn control(&self) -> RuntimeControl {
        self.control.clone()
    }

    fn connection(&self) -> Option<AutomationConnection> {
        let (server, _) = self.listening.as_ref()?;
        Some(AutomationConnection {
            endpoint: format!("http://{}/mcp", server.address()),
            token: self.credentials.as_ref()?.token().into(),
        })
    }

    fn take_diagnostic(&mut self) -> Option<String> {
        self.diagnostic.take()
    }

    fn service_one(
        &mut self,
        session: &mut Session,
        storage: &S,
        rom_directories: &[PathBuf],
        interrupt: &dyn Fn() -> bool,
    ) -> bool {
        let Some((_, calls)) = &mut self.listening else {
            return false;
        };
        let Ok(call) = calls.try_recv() else {
            return false;
        };
        if interrupt() {
            call.cancel();
        } else {
            call.execute_until(
                &mut Handler::new(session, storage, rom_directories),
                interrupt,
            );
        }
        true
    }

    fn stop(&mut self) {
        self.stop_listening();
    }

    fn restart(&mut self) -> Result<(), String> {
        // A listener that starts while closing stops at once.
        debug_assert!(!self.control.is_closing());
        if std::mem::take(&mut self.restore_listening) {
            self.bind()
                .map_err(|error| format!("Cannot restart local MCP: {error}"))?;
        }
        Ok(())
    }
}

impl Drop for DesktopAutomation {
    fn drop(&mut self) {
        self.stop_listening();
        for server in self.draining.drain(..) {
            let _ = server.join();
        }
    }
}

#[cfg(test)]
#[path = "automation_tests.rs"]
mod tests;
