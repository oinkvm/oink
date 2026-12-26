//! Launch eligibility never implies permission to use physical-console input.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Connection {
    Active,
    Disconnected,
    Other,
}

pub(crate) struct Session {
    pub id: u32,
    pub physical_console: u32,
    pub connection: Connection,
    pub protocol: Option<u16>,
}
impl Session {
    fn valid_id(&self) -> bool {
        self.id != 0 && self.id != u32::MAX
    }
    pub(crate) fn console(&self) -> bool {
        self.valid_id()
            && self.id == self.physical_console
            && self.connection == Connection::Active
            && self.protocol == Some(0)
    }
    fn active_rdp(&self) -> bool {
        self.valid_id() && self.connection == Connection::Active && self.protocol == Some(2)
    }
    pub(crate) fn launch_allowed(&self) -> bool {
        self.console() || self.active_rdp()
    }
    /// Only a known non-interactive session may defer the physical input checks.
    /// A missing console or a failed WTS query alone cannot establish that.
    pub(crate) fn uses_ipc_health(&self) -> bool {
        self.active_rdp() || (self.valid_id() && self.connection == Connection::Disconnected)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn active_rdp_can_launch_but_never_obtains_console_authority() {
        let mut s = Session {
            id: 2,
            physical_console: 1,
            connection: Connection::Active,
            protocol: Some(2),
        };
        assert!(s.launch_allowed());
        assert!(!s.console());
        s.physical_console = 2;
        assert!(!s.console(), "console ID alone does not authorize RDP");
        s.protocol = Some(0);
        assert!(s.console());
        assert!(s.launch_allowed());
        s.connection = Connection::Disconnected;
        assert!(!s.console());
        assert!(!s.launch_allowed());
        s.protocol = Some(2);
        assert!(!s.launch_allowed(), "disconnected RDP cannot launch");
    }
    #[test]
    fn only_active_rdp_and_disconnected_sessions_use_ipc_health() {
        let mut session = Session {
            id: 2,
            physical_console: 1,
            connection: Connection::Active,
            protocol: Some(2),
        };
        assert!(session.uses_ipc_health());
        // tscon can change the transport without changing this process or session ID.
        session.physical_console = 2;
        session.protocol = Some(0);
        assert!(session.console());
        assert!(!session.uses_ipc_health());
        session.physical_console = u32::MAX;
        assert!(!session.uses_ipc_health(), "console handover is not RDP");
        for protocol in [None, Some(1), Some(3)] {
            session.protocol = protocol;
            assert!(!session.uses_ipc_health());
        }
        session.connection = Connection::Other;
        session.protocol = Some(2);
        assert!(!session.uses_ipc_health(), "unknown state cannot waive input checks");
        session.connection = Connection::Disconnected;
        for protocol in [Some(0), Some(2), None] {
            session.protocol = protocol;
            assert!(session.uses_ipc_health());
            assert!(!session.launch_allowed());
        }
    }

    #[test]
    fn unknown_and_invalid_sessions_fail_closed() {
        for id in [0, u32::MAX, 2] {
            let s = Session {
                id,
                physical_console: id,
                connection: Connection::Active,
                protocol: None,
            };
            assert!(!s.console());
            assert!(!s.launch_allowed());
            assert!(!s.uses_ipc_health());
        }
        for id in [0, u32::MAX] {
            let s = Session {
                id,
                physical_console: id,
                connection: Connection::Active,
                protocol: Some(2),
            };
            assert!(!s.launch_allowed());
            assert!(!s.uses_ipc_health());
        }
    }
}
