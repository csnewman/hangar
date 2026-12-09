// The browser end of a terminal session: a WebSocket to the server, which
// carries the guest agent's terminal frames (crates/agent/src/terminal.rs),
// each as one message.

import { Heartbeat } from '../heartbeat'

export interface SessionInfo {
  id: string
  title: string
  created: string
  clients: number
  cols: number
  rows: number
}

interface Reply {
  err?: string
  session?: SessionInfo
  history?: number
  owner?: boolean
  // Where in the session's output, in bytes from its start, the output
  // that follows begins; from an agent that says.
  from?: number
  // Whether that is where this connection had read to, asked as since:
  // the output carries on from what the terminal shows.
  resumed?: boolean
}

// Where the output an attach sends begins, and whether it carries on from
// what was read before.
export interface Start {
  from?: number
  resumed: boolean
}

// TerminalSize is the terminal's size, as the server tells it: how many
// connections are attached, and whether this one holds the size.
export interface TerminalSize {
  cols: number
  rows: number
  viewers: number
  mine: boolean
}

// Frame types, as the agent's terminal has them.
const INPUT = 0x69 // 'i'
const RESIZE = 0x72 // 'r'
const OUTPUT = 0x6f // 'o'
const PREFER = 0x70 // 'p'
const SIZE = 0x73 // 's'
const EXIT = 0x78 // 'x'

export interface ConnectionEvents {
  // attached is called with the session once the server has attached to it,
  // before any of its output: the output that follows starts with a replay
  // of the session's recent history, history bytes long, or when start says
  // it is resumed, only what followed what was read before. mine is whether
  // this connection holds the size.
  attached(session: SessionInfo, history: number, mine: boolean, start: Start): void
  output(data: Uint8Array): void
  // size is called whenever the terminal's size, its viewers or who holds
  // the size changes.
  size(size: TerminalSize): void
  // exited is called when the session's shell exits.
  exited(code: number): void
  // lost is called when the connection drops without the shell exiting,
  // with why if the server said.
  lost(reason: string): void
}

// Connection is one attach to a session. It does not reconnect: the caller
// decides, since a refused attach and a dropped network want different
// answers.
export class Connection {
  private ws: WebSocket
  private beat: Heartbeat
  private done = false
  private encoder = new TextEncoder()

  constructor(
    env: string,
    session: string | undefined,
    dir: string | undefined,
    cols: number,
    rows: number,
    events: ConnectionEvents,
    since?: number,
  ) {
    const q = new URLSearchParams({ cols: String(cols), rows: String(rows) })
    if (session) {
      q.set('session', session)
      if (since !== undefined) q.set('since', String(since))
    } else if (dir) q.set('dir', dir)
    const scheme = location.protocol === 'https:' ? 'wss' : 'ws'
    this.ws = new WebSocket(`${scheme}://${location.host}/api/frontend/environments/${env}/terminal?${q}`)
    this.ws.binaryType = 'arraybuffer'

    let attached = false
    this.beat = new Heartbeat(this.ws, (why) => this.finish(() => events.lost(attached ? why : 'could not connect')))
    this.ws.onmessage = (e) => {
      if (typeof e.data === 'string') {
        if (this.beat.answered(e.data)) return
        const reply = JSON.parse(e.data) as Reply
        if (reply.err || !reply.session) {
          this.finish(() => events.lost(reply.err ?? 'the session could not be opened'))
          return
        }
        attached = true
        events.attached(reply.session, reply.history ?? 0, reply.owner ?? false, {
          from: reply.from,
          resumed: reply.resumed ?? false,
        })
        return
      }
      const msg = new Uint8Array(e.data as ArrayBuffer)
      if (msg.length === 0) return
      if (msg[0] === OUTPUT) {
        events.output(msg.subarray(1))
      } else if (msg[0] === SIZE && msg.length === 8) {
        const v = new DataView(msg.buffer, msg.byteOffset + 1, 7)
        events.size({ cols: v.getUint16(0), rows: v.getUint16(2), viewers: v.getUint16(4), mine: v.getUint8(6) === 1 })
      } else if (msg[0] === EXIT) {
        const code = msg.length >= 5 ? new DataView(msg.buffer, msg.byteOffset + 1, 4).getInt32(0) : 0
        this.finish(() => events.exited(code))
      }
    }
    this.ws.onclose = (e) => {
      this.finish(() => events.lost(attached ? e.reason || 'the connection dropped' : e.reason || 'could not connect'))
    }
  }

  private finish(report: () => void) {
    if (this.done) return
    this.done = true
    this.beat.stop()
    report()
    this.ws.close()
  }

  input(data: string | Uint8Array) {
    const bytes = typeof data === 'string' ? this.encoder.encode(data) : data
    const msg = new Uint8Array(bytes.length + 1)
    msg[0] = INPUT
    msg.set(bytes, 1)
    this.send(msg)
  }

  // claim asks for the terminal to be this size, and this connection to
  // hold it.
  claim(cols: number, rows: number) {
    this.sized(RESIZE, cols, rows)
  }

  // prefer says what size this window would have the terminal: its size,
  // while this connection holds it.
  prefer(cols: number, rows: number) {
    this.sized(PREFER, cols, rows)
  }

  private sized(typ: number, cols: number, rows: number) {
    const msg = new Uint8Array(5)
    msg[0] = typ
    const v = new DataView(msg.buffer)
    v.setUint16(1, cols)
    v.setUint16(3, rows)
    this.send(msg)
  }

  private send(msg: Uint8Array<ArrayBuffer>) {
    if (this.ws.readyState === WebSocket.OPEN) this.ws.send(msg)
  }

  close() {
    this.done = true
    this.beat.stop()
    this.ws.close()
  }
}
