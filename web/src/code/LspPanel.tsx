import { Copy, Play, RefreshCw, Settings, SquareTerminal } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'

import { formatAgo } from '../components/format'
import type { CodeClient, GolandStatus, ServerInfo } from './client'
import { copyText, shortcut } from './ContextMenu'
import type { Languages, ServerState } from './lsp'

// ServerChip says, in the status bar, what knows the file's code: its
// language server, starting, running, or missing. Clicked, it opens the
// server's panel above it.
export function ServerChip({
  server,
  readOnly,
  client,
  languages,
}: {
  server: ServerState | null
  readOnly: boolean
  client: CodeClient
  languages: Languages | null
}) {
  const [open, setOpen] = useState(false)
  const box = useRef<HTMLDivElement>(null)
  useEffect(() => {
    if (!open) return
    const away = (e: MouseEvent) => {
      if (box.current && !box.current.contains(e.target as Node)) setOpen(false)
    }
    const key = (e: KeyboardEvent) => e.key === 'Escape' && setOpen(false)
    document.addEventListener('mousedown', away, true)
    document.addEventListener('keydown', key, true)
    return () => {
      document.removeEventListener('mousedown', away, true)
      document.removeEventListener('keydown', key, true)
    }
  }, [open])

  if (!server && !readOnly) return null
  let text = ''
  let tip = ''
  let cls = 'code-lsp'
  if (server?.state === 'starting') text = 'Starting language server…'
  else if (server?.state === 'ready') {
    text = server.command
    tip = `${server.command} knows this file's code: ${shortcut('Mod+B')} or ${shortcut('Mod')}-click goes to a definition, ${shortcut('Alt+F7')} finds usages, ${shortcut('Shift+F6')} renames. Click for its details.`
  } else if (server?.state === 'untrusted') {
    text = 'Restricted'
    tip = `No language server: ${server.folder} is not trusted to run its code.`
  } else if (server?.state === 'missing' && server.goland?.state === 'downloading') {
    text = 'Downloading Go by GoLand…'
    tip = `${server.why}. Click for its progress.`
  } else if (server?.state === 'missing' && server.goland?.state === 'checking') {
    text = 'Looking up Go by GoLand…'
    tip = `${server.why}.`
  } else if (server?.state === 'missing') {
    text = server.stopped ? `${server.language} server stopped` : 'No language server'
    tip = `${server.why}. Click for what to do.`
    cls += ' code-lsp-missing'
  }
  const clickable = !!languages && (server?.state === 'ready' || server?.state === 'missing')
  return (
    <div className="code-lsp-box" ref={box}>
      {open && server && languages && server.state !== 'starting' && (
        <LspPanel server={server} client={client} languages={languages} onClose={() => setOpen(false)} />
      )}
      <div className={cls}>
        {readOnly && <span className="code-lsp-ro">Read-only</span>}
        {text &&
          (clickable ? (
            <button type="button" className="code-lsp-btn" title={tip} onClick={() => setOpen((o) => !o)}>
              {text}
            </button>
          ) : (
            <span title={tip || undefined}>{text}</span>
          ))}
      </div>
    </div>
  )
}

// LspPanel is a language server's panel: for one running, what it is, how
// long it has run, who uses it, its log and the messages passed, and
// restarting it; for none, why, and how to install one or name another.
function LspPanel({
  server,
  client,
  languages,
  onClose,
}: {
  server: Exclude<ServerState, { state: 'starting' }>
  client: CodeClient
  languages: Languages
  onClose: () => void
}) {
  const [info, setInfo] = useState<ServerInfo | null>(null)
  const [error, setError] = useState('')
  const [tab, setTab] = useState<'log' | 'messages'>('messages')
  const [busy, setBusy] = useState(false)

  // Kept current while open: the log and messages move.
  useEffect(() => {
    let live = true
    const load = () =>
      languages.info(server.language).then(
        (i) => live && setInfo(i),
        (e: Error) => live && setError(e.message),
      )
    load()
    const t = setInterval(load, 2000)
    return () => {
      live = false
      clearInterval(t)
    }
  }, [languages, server.language])

  const restart = async () => {
    setBusy(true)
    try {
      await languages.restart(server.language)
      onClose()
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }

  // The settings file, made if there is none, for naming a server.
  const openSettings = async () => {
    try {
      await client.saveSettings(await client.settings())
      if (!client.settingsPath) throw new Error('the environment did not say where the settings are')
      languages.openFile(client.settingsPath)
      onClose()
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    }
  }

  const running = info?.running ? info : null
  const name = running?.serverInfo?.name ?? (server.state === 'ready' ? server.command : server.language)
  const goland = (info && !info.running && 'goland' in info ? info.goland : undefined) ??
    (server.state === 'missing' ? server.goland : undefined)

  return (
    <div className="code-lsp-panel" role="dialog" aria-label={`${server.language} language server`}>
      <div className="code-lsp-panel-head">
        <span className={running ? 'code-lsp-dot code-lsp-dot-on' : 'code-lsp-dot'} />
        <strong>{running || server.state === 'ready' ? name : `No ${server.language} language server`}</strong>
        {running?.serverInfo?.version && (
          <span className="muted small" title={running.serverInfo.version}>
            {shortVersion(running.serverInfo.version)}
          </span>
        )}
        {running && <span className="muted small">· {server.language}</span>}
        <span className="code-tool-spacer" />
        {running && (
          <button type="button" className="btn btn-sm" disabled={busy} onClick={restart}>
            <RefreshCw size={12} /> Restart
          </button>
        )}
      </div>
      {error && <p className="code-note code-note-error">{error}</p>}
      {server.language === 'go' && <GoServerChoice client={client} languages={languages} onError={setError} />}

      {running && (
        <>
          <dl className="code-lsp-facts">
            <dt>Running</dt>
            <dd>
              since {formatAgo(new Date(running.started).toISOString())}
              {running.pid !== undefined && <span className="muted"> · pid {running.pid}</span>}
            </dd>
            <dt>Command</dt>
            <dd className="code-lsp-cmd">
              <code>{[running.path, ...running.args].join(' ')}</code>
              <button
                type="button"
                className="code-tool-btn"
                title="Copy the command"
                onClick={() => copyText([running.path, ...running.args].join(' '))}
              >
                <Copy size={11} />
              </button>
            </dd>
            <dt>Folder</dt>
            <dd>
              <code>{running.root}</code>
            </dd>
            <dt>Used by</dt>
            <dd>
              {running.tabs} browser tab{running.tabs === 1 ? '' : 's'}, {running.documents} file
              {running.documents === 1 ? '' : 's'} open
            </dd>
          </dl>
          <div className="code-changes-mode" role="tablist">
            <button type="button" role="tab" aria-selected={tab === 'messages'} onClick={() => setTab('messages')}>
              Messages
            </button>
            <button type="button" role="tab" aria-selected={tab === 'log'} onClick={() => setTab('log')}>
              Log
            </button>
          </div>
          {tab === 'log' ? (
            <pre className="code-lsp-log">{running.log.trim() || 'The server has written nothing to its log.'}</pre>
          ) : (
            <div className="code-lsp-log code-lsp-trace">
              {[...running.trace].reverse().map((m, i) => (
                <div key={i} className={m.error ? 'code-lsp-trace-error' : undefined} title={m.error}>
                  <span className="muted">{new Date(m.t).toLocaleTimeString()}</span>
                  <span className="code-lsp-dir">{m.dir === 'to' ? '→' : '←'}</span>
                  <span>{m.method ?? `answer ${m.id}`}</span>
                  {m.kind === 'response' && m.method && <span className="muted">answered</span>}
                  {m.ms !== undefined && <span className="muted">{m.ms} ms</span>}
                  {m.error && <span className="code-lsp-err">{m.error}</span>}
                </div>
              ))}
              {running.trace.length === 0 && <p className="code-note">No messages yet.</p>}
            </div>
          )}
        </>
      )}

      {!running && goland && (
        <GolandSetup status={goland} client={client} languages={languages} onClose={onClose} onError={setError} />
      )}

      {!running && !goland && (
        <div className="code-lsp-missing-body">
          <p>
            {server.state === 'missing'
              ? server.why.charAt(0).toUpperCase() + server.why.slice(1) + '.'
              : `The ${server.language} server is not running.`}
          </p>
          {info && !info.running && 'install' in info && info.install.length > 0 && (
            <>
              <p className="muted small">Install one, then try again:</p>
              {info.install.map((s) => (
                <div key={s.command} className="code-lsp-install">
                  <strong>{s.command}</strong>
                  {s.install ? (
                    <>
                      <code>{s.install}</code>
                      <button
                        type="button"
                        className="code-tool-btn"
                        title="Run it in a new terminal session"
                        onClick={() => {
                          languages.run(s.install!)
                          onClose()
                        }}
                      >
                        <SquareTerminal size={13} />
                      </button>
                      <button type="button" className="code-tool-btn" title="Copy" onClick={() => copyText(s.install!)}>
                        <Copy size={12} />
                      </button>
                    </>
                  ) : (
                    <span className="muted small">see its documentation</span>
                  )}
                </div>
              ))}
            </>
          )}
          {info && !info.running && !('install' in info) && (
            <p className="muted small">
              <code>{info.command}</code> is installed at <code>{info.path}</code>.
            </p>
          )}
          <div className="code-lsp-actions">
            <button
              type="button"
              className="btn btn-sm btn-primary"
              onClick={() => {
                languages.retry(server.language)
                onClose()
              }}
            >
              <Play size={12} /> {server.state === 'missing' && server.stopped ? 'Start again' : 'Try again'}
            </button>
            <button
              type="button"
              className="btn btn-sm"
              title={`Name a server for ${server.language} in the settings' languageServers`}
              onClick={openSettings}
            >
              <Settings size={12} /> Choose a server…
            </button>
          </div>
        </div>
      )}
    </div>
  )
}

// GoServerChoice is which server Go has, gopls or Go by GoLand, as the
// settings say; choosing one starts Go's server again with it.
function GoServerChoice({
  client,
  languages,
  onError,
}: {
  client: CodeClient
  languages: Languages
  onError: (e: string) => void
}) {
  const [chosen, setChosen] = useState<'gopls' | 'goland' | null>(null)
  useEffect(() => {
    let live = true
    client.settings().then(
      (s) => live && setChosen(s.goServer === 'goland' ? 'goland' : 'gopls'),
      (e: Error) => live && onError(e.message),
    )
    return () => {
      live = false
    }
  }, [client, onError])
  const choose = async (v: 'gopls' | 'goland') => {
    if (v === chosen) return
    try {
      const s = { ...(await client.settings()) }
      if (v === 'goland') s.goServer = 'goland'
      else delete s.goServer
      await client.saveSettings(s)
      setChosen(v)
      await languages.restart('go')
      languages.retry('go')
    } catch (e) {
      onError(e instanceof Error ? e.message : String(e))
    }
  }
  return (
    <div className="code-lsp-choice">
      <span className="muted small">Server</span>
      <div className="code-changes-mode" role="radiogroup" aria-label="Go's language server">
        <button type="button" role="radio" aria-checked={chosen === 'gopls'} onClick={() => choose('gopls')}>
          gopls
        </button>
        <button type="button" role="radio" aria-checked={chosen === 'goland'} onClick={() => choose('goland')}>
          Go by GoLand
        </button>
      </div>
      {chosen === 'goland' && <span className="muted small">JetBrains' preview, downloaded into the environment</span>}
    </div>
  )
}

// The regions JetBrains offers its terms for, and what may be sent to it.
const GOLAND_REGIONS: [string, string][] = [
  ['africa', 'Africa'],
  ['americas', 'Americas'],
  ['apac', 'Asia (Except Mainland China)'],
  ['china', 'Mainland China'],
  ['europe', 'Europe'],
  ['middle_east', 'Middle East'],
  ['oceania', 'Oceania'],
]
const GOLAND_SHARING: [string, string][] = [
  ['none', "Don't Send"],
  ['anonymous', 'Send Anonymous Statistics'],
  ['full', 'Send Detailed Statistics'],
]

// GolandSetup is Go by GoLand before it can start: its latest build looked
// up or downloading, its terms to accept with the region and statistics
// JetBrains asks for, or why it cannot be had.
function GolandSetup({
  status,
  client,
  languages,
  onClose,
  onError,
}: {
  status: GolandStatus
  client: CodeClient
  languages: Languages
  onClose: () => void
  onError: (e: string) => void
}) {
  const [region, setRegion] = useState('')
  const [sharing, setSharing] = useState('none')
  const [busy, setBusy] = useState(false)
  useEffect(() => {
    let live = true
    client.settings().then((s) => {
      const g = (s.goland ?? {}) as { region?: string; dataSharing?: string }
      if (!live) return
      if (g.region) setRegion(g.region)
      if (g.dataSharing) setSharing(g.dataSharing)
    }, () => {})
    return () => {
      live = false
    }
  }, [client])
  const mb = (n?: number) => Math.round((n ?? 0) / (1 << 20))
  const accept = async () => {
    setBusy(true)
    try {
      const s = { ...(await client.settings()) }
      s.goServer = 'goland'
      s.goland = { ...((s.goland ?? {}) as object), eula: status.hash, region, dataSharing: sharing }
      await client.saveSettings(s)
      languages.retry('go')
      onClose()
    } catch (e) {
      onError(e instanceof Error ? e.message : String(e))
    } finally {
      setBusy(false)
    }
  }
  const again = async () => {
    try {
      await client.golandCheck()
      languages.retry('go')
    } catch (e) {
      onError(e instanceof Error ? e.message : String(e))
    }
  }
  if (status.state === 'checking') return <p className="code-note">Looking up Go by GoLand's latest build…</p>
  if (status.state === 'downloading')
    return (
      <div className="code-lsp-missing-body">
        <p>
          Downloading Go by GoLand… {mb(status.got)}
          {status.total ? ` of ${mb(status.total)}` : ''} MB
        </p>
        <progress className="code-lsp-progress" value={status.got ?? 0} max={status.total || undefined} />
      </div>
    )
  if (status.state === 'terms')
    return (
      <div className="code-lsp-missing-body">
        <p>
          Go by GoLand {status.version} is downloaded. To start it, accept JetBrains' terms for it, and choose your
          region and what it sends to JetBrains.
        </p>
        <pre className="code-lsp-terms">{status.terms}</pre>
        <div className="code-lsp-consent">
          <label>
            Region
            <select value={region} onChange={(e) => setRegion(e.target.value)}>
              <option value="" disabled>
                Choose…
              </option>
              {GOLAND_REGIONS.map(([v, l]) => (
                <option key={v} value={v}>
                  {l}
                </option>
              ))}
            </select>
          </label>
          <label>
            Usage statistics
            <select value={sharing} onChange={(e) => setSharing(e.target.value)}>
              {GOLAND_SHARING.map(([v, l]) => (
                <option key={v} value={v}>
                  {l}
                </option>
              ))}
            </select>
          </label>
        </div>
        <div className="code-lsp-actions">
          <button type="button" className="btn btn-sm btn-primary" disabled={!region || busy} onClick={accept}>
            <Play size={12} /> Accept and Start
          </button>
        </div>
      </div>
    )
  return (
    <div className="code-lsp-missing-body">
      <p>
        {status.state === 'unavailable'
          ? `Go by GoLand is unavailable here: ${status.message ?? ''}`
          : `Go by GoLand could not be downloaded: ${status.message ?? 'no reason was given'}`}
      </p>
      <div className="code-lsp-actions">
        <button type="button" className="btn btn-sm btn-primary" onClick={again}>
          <RefreshCw size={12} /> Try again
        </button>
      </div>
    </div>
  )
}

// shortVersion is a server's version for its panel's head. gopls gives its
// whole build as JSON; its module's version is what a person means.
function shortVersion(v: string): string {
  if (v.startsWith('{')) {
    try {
      const b = JSON.parse(v) as { Version?: string; Main?: { Version?: string } }
      const found = b.Main?.Version ?? b.Version
      if (found) return found
    } catch {
      // Not JSON after all.
    }
  }
  return v.length > 40 ? `${v.slice(0, 40)}…` : v
}
