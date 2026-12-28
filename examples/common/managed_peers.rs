//! Hold 256 separate TCP exchanges open across one operator rollback.

use super::{Coordinator, Handler, Operator, Peer, Phase, Result, Role, WAIT, Wave};
use std::io::{Read, Write};
use std::net::Shutdown;
use std::process;

pub(super) fn rollback(control: &mut Coordinator<Role>, id: u64, first: Peer) -> Result<()> {
    let mut sockets = vec![first];
    let mut members = vec![control.register(id, None)?];
    for _ in 1..256 {
        sockets.push(Peer::new()?);
        members.push(control.register(id, None)?);
    }
    let mut pipe = control.prepare(&Operator, id, WAIT)?;
    pipe.set_read_timeout(Some(WAIT))?;
    pipe.set_write_timeout(Some(WAIT))?;
    let wave = Wave::Connections(members.iter().step_by(8).map(|m| m.id()).collect());
    let preview = control.assignments(&Operator, id, Some(&wave))?;
    assert_eq!(
        preview
            .iter()
            .filter(|a| a.next == Some(Handler::Candidate))
            .count(),
        32
    );
    control.advance(&Operator, id, 0, &wave)?;

    // Admit every exchange before completing any of them. Give each request
    // sent to the shared B channel its own tag, outside the failure fixture.
    let mut pinned = Vec::new();
    for (index, (peer, member)) in sockets.iter_mut().zip(&mut members).enumerate() {
        let tag = 3 + (index / 8) as u8;
        peer.client.write_all(&[tag])?;
        let request = member.begin()?;
        let selected = index.is_multiple_of(8);
        assert_eq!(request.handler() == Handler::Candidate, selected);
        pinned.push((request, tag, selected));
    }
    assert_eq!(control.status(&Operator, id)?.routing.in_flight, 256);
    control.rollback(&Operator, id)?;
    let status = control.status(&Operator, id)?.routing;
    assert_eq!((status.phase, status.in_flight), (Phase::RolledBack, 256));

    let mut worker = None;
    for (index, (peer, (request, tag, selected))) in sockets.iter_mut().zip(pinned).enumerate() {
        let pid = peer.finish(request, tag, Some(&mut pipe))?;
        if selected {
            assert_ne!(pid, process::id());
            assert_eq!(*worker.get_or_insert(pid), pid);
        } else {
            assert_eq!(pid, process::id());
        }
        if index == 248 {
            // The last B exchange has finished. Seven A exchanges are still busy.
            pipe.shutdown(Shutdown::Write)?;
            assert_eq!(control.status(&Operator, id)?.routing.in_flight, 7);
            assert_eq!(pipe.read(&mut [0])?, 0);
        }
    }
    for (peer, member) in sockets.iter_mut().zip(&mut members) {
        assert_eq!(peer.exchange(member, 40, None)?, process::id());
    }
    let status = control.status(&Operator, id)?.routing;
    assert_eq!((status.live, status.in_flight), (256, 0));
    assert_eq!((status.source.completed, status.source.failed), (480, 0));
    assert_eq!(
        (status.candidate.completed, status.candidate.failed),
        (32, 0)
    );
    println!("verified 256 live connections, 32 pinned B requests and 512 ordered replies");
    Ok(())
}
