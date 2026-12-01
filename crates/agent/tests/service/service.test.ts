// Runs the Code tab's service, hangar-agent code (crates/agent), as the agent
// does and talks to it as two browser windows would: files, git, and one
// shared document edited from both sides and from the disk. HANGAR_CODE_BIN
// names the binary.
import { execFileSync, spawn } from 'node:child_process'
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readlinkSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync } from 'node:fs'
import { createHash } from 'node:crypto'
import { createServer } from 'node:http'
import { connect, type Socket } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { crc32, deflateRawSync } from 'node:zlib'
import { after, before, test } from 'node:test'
import assert from 'node:assert/strict'

import { collab, getSyncedVersion, receiveUpdates, sendableUpdates } from '@codemirror/collab'
import { ChangeSet, EditorState } from '@codemirror/state'

// Git here, and in the service the test starts, sees none of the machine's
// own configuration.
Object.assign(process.env, {
	GIT_CONFIG_GLOBAL: '/dev/null',
	GIT_CONFIG_NOSYSTEM: '1',
	GIT_AUTHOR_NAME: 'test',
	GIT_AUTHOR_EMAIL: 'test@localhost',
	GIT_COMMITTER_NAME: 'test',
	GIT_COMMITTER_EMAIL: 'test@localhost',
})

const dir = mkdtempSync(join(tmpdir(), 'hangar-code-'))
const root = join(dir, 'repo')
const sock = join(dir, 'code.sock')
const dockerSock = join(dir, 'docker.sock')
const git = (...args: string[]) =>
	execFileSync('git', ['-C', root, ...args])

let proc: ReturnType<typeof spawn>

before(async () => {
	execFileSync('git', ['init', '-q', '-b', 'main', root])
	writeFileSync(join(root, 'a.txt'), 'one\r\ntwo\r\n')
	git('add', '.')
	git('commit', '-q', '-m', 'first')
	const bin = process.env.HANGAR_CODE_BIN
	if (!bin) throw new Error('HANGAR_CODE_BIN names hangar-agent, whose code subcommand is the service under test')
	proc = spawn(bin, ['code', '--socket', sock, '--root', root], {
		stdio: 'inherit',
		// The settings file is in the home directory; Docker is the fake
		// engine the Docker test serves.
		env: {
			...process.env,
			HOME: dir,
			DOCKER_HOST: `unix://${dockerSock}`,
			HANGAR_WORKSPACE: join(dir, 'workspace', 'projects.code-workspace'),
		},
	})
	for (let i = 0; i < 100; i++) {
		try {
			await new Promise<void>((res, rej) => connect(sock).once('connect', function (this: Socket) { this.destroy(); res() }).once('error', rej))
			return
		} catch {
			await new Promise((r) => setTimeout(r, 50))
		}
	}
	throw new Error('the service did not start')
})

after(() => proc.kill())

// A shared document as the service has them: one authority, which a
// client sends its changes to and is sent everyone's, through
// @codemirror/collab as the browser has it, one update at a time. Its text
// is getText's, which reads it and inserts into it.
class CollabDoc {
	private state: EditorState
	private c: Client
	private n: number

	constructor(c: Client, n: number, version: number, text: string, client: string) {
		this.c = c
		this.n = n
		this.state = EditorState.create({ doc: text, extensions: collab({ startVersion: version, clientID: client }) })
	}

	getText(_name: string) {
		return {
			toString: () => this.state.doc.toString(),
			insert: (pos: number, text: string) => {
				this.state = this.state.update({ changes: { from: pos, insert: text } }).state
				this.push()
			},
		}
	}

	receive(version: number, updates: { changes: unknown; client: string }[]) {
		const skip = getSyncedVersion(this.state) - version
		for (const u of updates.slice(Math.max(0, skip))) {
			this.state = receiveUpdates(this.state, [{ changes: ChangeSet.fromJSON(u.changes), clientID: u.client }]).state
		}
		this.push()
	}

	private push() {
		const pending = sendableUpdates(this.state)
		if (pending.length === 0) return
		this.c
			.call('doc.push', { doc: this.n, version: getSyncedVersion(this.state), changes: pending.map((u) => u.changes.toJSON()) })
			.catch(() => {})
	}
}

// Client is one window: framed messages, JSON requests, and shared
// documents.
class Client {
	private sock: Socket
	private buf = Buffer.alloc(0)
	private next = 1
	private waiting = new Map<number, (m: any) => void>()
	events: any[] = []
	collabDocs = new Map<number, CollabDoc>()
	// Language servers' messages, by server.
	lsp: { server: number; msg: any }[] = []

	// at is the service's socket: the suite's own, or another's.
	constructor(at = sock) {
		this.sock = connect(at)
		this.sock.on('data', (c) => {
			this.buf = Buffer.concat([this.buf, c])
			while (this.buf.length >= 4 && this.buf.length >= 4 + this.buf.readUInt32BE(0)) {
				const f = this.buf.subarray(4, 4 + this.buf.readUInt32BE(0))
				this.buf = this.buf.subarray(4 + f.length)
				this.frame(f)
			}
		})
	}

	private write(frame: Buffer) {
		const len = Buffer.alloc(4)
		len.writeUInt32BE(frame.length)
		this.sock.write(Buffer.concat([len, frame]))
	}

	private frame(f: Buffer) {
		if (f[0] === 0x72) {
			const m = JSON.parse(f.subarray(1).toString())
			if (m.id) this.waiting.get(m.id)?.(m)
			else {
				this.events.push(m)
				if (m.event === 'doc.changes') this.collabDocs.get(m.params.doc)?.receive(m.params.version, m.params.updates)
			}
		} else if (f[0] === 0x6c) {
			this.lsp.push({ server: f.readUInt32BE(1), msg: JSON.parse(f.subarray(5).toString()) })
		}
	}

	call(method: string, params: Record<string, unknown> = {}): Promise<any> {
		const id = this.next++
		this.write(Buffer.concat([Buffer.from([0x72]), Buffer.from(JSON.stringify({ id, method, params }))]))
		return new Promise((res, rej) =>
			this.waiting.set(id, (m) => {
				if (m.error) return rej(new Error(m.error))
				res(m.result)
			}),
		)
	}

	sendLsp(server: number, msg: unknown) {
		const hdr = Buffer.alloc(5)
		hdr[0] = 0x6c
		hdr.writeUInt32BE(server, 1)
		this.write(Buffer.concat([hdr, Buffer.from(JSON.stringify(msg))]))
	}

	async open(path: string): Promise<CollabDoc> {
		const r = await this.call('doc.open', { path })
		const doc = new CollabDoc(this, r.doc, r.version, r.text, r.client)
		this.collabDocs.set(r.doc, doc)
		return doc
	}

	close() {
		this.sock.destroy()
	}
}

async function until(what: string, ok: () => boolean) {
	for (let i = 0; i < 100; i++) {
		if (ok()) return
		await new Promise((r) => setTimeout(r, 50))
	}
	assert.fail(`timed out waiting for ${what}`)
}

test('files, git and a shared document', async () => {
	const a = new Client()
	const b = new Client()
	try {
		const settings = join(dir, '.config', 'hangar', 'code.json')
		// A service told of no trust list trusts every folder.
		const { service, ...hello } = await a.call('hello')
		assert.deepEqual(hello, { root, home: root, settings, trusted: true })
		// The service says what it is: its protocol, its build and its features.
		assert.equal(service.protocol, 1)
		assert.ok(service.build)
		assert.ok(service.features.includes('ping'))
		const list = await a.call('fs.list', { path: '.' })
		assert.ok(list.some((e: any) => e.name === 'a.txt' && !e.dir))

		const st = await a.call('git.status')
		assert.equal(st.repo, true)
		assert.deepEqual(
			st.repos.map((r: any) => [r.path, r.name, r.kind, r.branch]),
			[['', 'repo', 'folder', 'main']],
		)
		assert.equal(st.changes.length, 0)

		// Both windows open the file and see it, line endings as LF.
		const da = await a.open('a.txt')
		const db = await b.open('a.txt')
		await until('the document to load', () => da.getText('text').toString() === 'one\ntwo\n')
		await until('the second window to load', () => db.getText('text').toString() === 'one\ntwo\n')

		// An edit in one window reaches the other and, shortly, the disk,
		// with the file's CRLF endings kept.
		da.getText('text').insert(4, 'middle\n')
		await until('the edit to reach the other window', () => db.getText('text').toString() === 'one\nmiddle\ntwo\n')
		await until('the edit to reach the disk', () => readFileSync(join(root, 'a.txt'), 'utf8') === 'one\r\nmiddle\r\ntwo\r\n')

		// A change on disk -- an agent editing the file -- reaches both.
		writeFileSync(join(root, 'a.txt'), 'one\r\nmiddle\r\ntwo\r\nthree\r\n')
		await until('the disk change to reach a window', () => da.getText('text').toString() === 'one\nmiddle\ntwo\nthree\n')
		await until('the disk change to reach the other', () => db.getText('text').toString() === 'one\nmiddle\ntwo\nthree\n')

		const st2 = await a.call('git.status')
		assert.deepEqual(st2.changes.map((c: any) => [c.path, c.worktree]), [['a.txt', 'M']])
		const diff = await a.call('git.diff', { path: 'a.txt' })
		assert.equal(diff.head, 'one\r\ntwo\r\n')
		assert.equal(diff.working, 'one\r\nmiddle\r\ntwo\r\nthree\r\n')

		await a.call('git.stage', { path: 'a.txt' })
		await a.call('git.commit', { message: 'second' })
		assert.equal((await a.call('git.status')).changes.length, 0)

		await assert.rejects(a.call('doc.open', { path: 'missing.txt' }))

		// A file deleted while open is announced, and an edit afterwards does
		// not bring it back.
		writeFileSync(join(root, 'gone.txt'), 'soon gone\n')
		const dg = await a.open('gone.txt')
		await until('the file to load', () => dg.getText('text').toString() === 'soon gone\n')
		rmSync(join(root, 'gone.txt'))
		await until('the deletion to be announced', () =>
			a.events.some((e) => e.event === 'doc.deleted' && e.params.path === join(root, 'gone.txt')),
		)
		dg.getText('text').insert(0, 'typed after: ')
		await new Promise((r) => setTimeout(r, 1000))
		assert.equal(existsSync(join(root, 'gone.txt')), false)
	} finally {
		a.close()
		b.close()
	}
})

// A tab whose connection dropped opens its documents again where it left
// off, as the same client, so the changes it had pushed are recognised as
// its own.
test('a document opened again after a dropped connection carries on', async () => {
	writeFileSync(join(root, 'resume.txt'), 'start\n')
	const a = new Client()
	const b = new Client()
	let again: Client | undefined
	try {
		const ra = await a.call('doc.open', { path: 'resume.txt' })
		const rb = await b.call('doc.open', { path: 'resume.txt' })
		assert.equal(ra.epoch, rb.epoch)
		assert.equal(ra.version, 0)
		await a.call('doc.push', { doc: ra.doc, version: 0, changes: [[6, [0, 'a']]] })
		a.close()
		await b.call('doc.push', { doc: rb.doc, version: 1, changes: [[[0, 'b'], 7]] })

		again = new Client()
		const resumed = await again.call('doc.open', { path: 'resume.txt', epoch: ra.epoch, client: ra.client, since: 1 })
		assert.equal(resumed.client, ra.client)
		assert.equal(resumed.version, 1)
		assert.equal(resumed.text, undefined)
		assert.deepEqual(resumed.updates, [{ changes: [[0, 'b'], 7], client: rb.client }])

		// Another load of the document, or a client already there, starts
		// afresh.
		const other = await again.call('doc.open', { path: 'resume.txt', epoch: 'elsewhere', client: ra.client, since: 1 })
		assert.notEqual(other.client, ra.client)
		assert.equal(other.version, 2)
		assert.equal(other.text, 'bstart\na')
		const taken = await again.call('doc.open', { path: 'resume.txt', epoch: ra.epoch, client: rb.client, since: 1 })
		assert.notEqual(taken.client, rb.client)
		assert.equal(taken.text, 'bstart\na')
	} finally {
		a.close()
		b.close()
		again?.close()
		rmSync(join(root, 'resume.txt'))
	}
})

// Every tab with a document open is told which version is on disk once it
// is saved, and why it could not be when a write fails; a failed write is
// made again on the next change.
test('a document says when it is saved, and why it is not', async () => {
	writeFileSync(join(root, 'saved.txt'), 'one\n')
	const a = new Client()
	const b = new Client()
	try {
		const ra = await a.call('doc.open', { path: 'saved.txt' })
		const rb = await b.call('doc.open', { path: 'saved.txt' })
		assert.equal(ra.saved, ra.version, 'the file as opened is on disk')
		const savedAt = (c: Client, v: number) =>
			c.events.some((e) => e.event === 'doc.saved' && e.params.version === v && !e.params.error)
		await a.call('doc.push', { doc: ra.doc, version: 0, changes: [[4, [0, 'two', '']]] })
		await until('both tabs told it is saved', () => savedAt(a, 1) && savedAt(b, 1))
		assert.equal(readFileSync(join(root, 'saved.txt'), 'utf8'), 'one\ntwo\n')

		chmodSync(join(root, 'saved.txt'), 0o444)
		await a.call('doc.push', { doc: ra.doc, version: 1, changes: [[8, [0, 'three', '']]] })
		await until('told it could not be saved', () =>
			b.events.some((e) => e.event === 'doc.saved' && e.params.error && e.params.version === 1),
		)
		chmodSync(join(root, 'saved.txt'), 0o644)
		await a.call('doc.push', { doc: ra.doc, version: 2, changes: [[14, [0, 'four', '']]] })
		await until('saved once it can be', () => savedAt(b, 3))
		assert.equal(readFileSync(join(root, 'saved.txt'), 'utf8'), 'one\ntwo\nthree\nfour\n')
		assert.ok(rb.doc)
	} finally {
		a.close()
		b.close()
		rmSync(join(root, 'saved.txt'), { force: true })
	}
})

test('partial staging, amending, branches, push and pull', async () => {
	const a = new Client()
	try {
		// Stage part of a file: the index takes the content given, the
		// working tree keeps the rest.
		writeFileSync(join(root, 'p.txt'), 'one\ntwo\n')
		git('add', 'p.txt')
		git('commit', '-q', '-m', 'p')
		writeFileSync(join(root, 'p.txt'), 'ONE\ntwo\nthree\n')
		assert.deepEqual(await a.call('git.show', { path: 'p.txt', from: 'index' }), { text: 'one\ntwo\n' })
		await a.call('git.setIndex', { path: 'p.txt', content: 'ONE\ntwo\n' })
		assert.equal(git('show', ':p.txt').toString(), 'ONE\ntwo\n')
		assert.equal(readFileSync(join(root, 'p.txt'), 'utf8'), 'ONE\ntwo\nthree\n')
		assert.deepEqual(await a.call('git.show', { path: 'nothing.txt', from: 'HEAD' }), { text: null })

		// Amend with no message keeps the last one.
		await a.call('git.commit', { message: 'partial' })
		await a.call('git.stage', { path: 'p.txt' })
		await a.call('git.commit', { message: '', amend: true })
		assert.equal(await a.call('git.lastMessage'), 'partial')
		assert.equal(git('show', 'HEAD:p.txt').toString(), 'ONE\ntwo\nthree\n')
		await assert.rejects(a.call('git.commit', { message: ' ' }))

		// A branch, pushed to a remote it then tracks.
		const remote = join(dir, 'remote.git')
		execFileSync('git', ['init', '-q', '--bare', remote])
		git('remote', 'add', 'origin', remote)
		await a.call('git.createBranch', { name: 'feature' })
		await assert.rejects(a.call('git.createBranch', { name: 'bad..name' }))
		await a.call('git.push')
		let br = await a.call('git.branches')
		assert.equal(br.current, 'feature')
		assert.deepEqual(br.local.find((b: any) => b.name === 'feature'), { name: 'feature', upstream: 'origin/feature', ahead: 0, behind: 0 })
		assert.ok(br.remote.includes('origin/feature'))

		// Someone else pushes; fetch sees it, pull fast-forwards to it.
		const other = join(dir, 'other')
		execFileSync('git', ['clone', '-q', '-b', 'feature', remote, other])
		writeFileSync(join(other, 'theirs.txt'), 'theirs\n')
		execFileSync('git', ['-C', other, 'add', '.'])
		execFileSync('git', ['-C', other, 'commit', '-q', '-m', 'theirs'])
		execFileSync('git', ['-C', other, 'push', '-q'])
		await a.call('git.fetch')
		br = await a.call('git.branches')
		assert.equal(br.local.find((b: any) => b.name === 'feature').behind, 1)
		await a.call('git.pull')
		assert.equal(readFileSync(join(root, 'theirs.txt'), 'utf8'), 'theirs\n')

		// Back to main, and to a remote branch with no local one.
		await a.call('git.checkout', { name: 'main' })
		assert.equal((await a.call('git.status')).repos[0].branch, 'main')
		execFileSync('git', ['-C', other, 'checkout', '-q', '-b', 'only-remote'])
		execFileSync('git', ['-C', other, 'push', '-q', 'origin', 'only-remote'])
		await a.call('git.fetch')
		await a.call('git.checkout', { name: 'origin/only-remote' })
		br = await a.call('git.branches')
		assert.equal(br.current, 'only-remote')
		assert.equal(br.local.find((b: any) => b.name === 'only-remote').upstream, 'origin/only-remote')
	} finally {
		a.close()
	}
})

test("a commit's actions and a branch's: check out, branch, cherry-pick, revert, reset, merge, rebase, rename and delete", async () => {
	const a = new Client()
	try {
		git('checkout', '-q', '-b', 'acts')
		const commit = (name: string, text: string) => {
			writeFileSync(join(root, name), text)
			git('add', name)
			git('commit', '-q', '-m', name)
			return git('rev-parse', 'HEAD').toString().trim()
		}
		const first = commit('a1.txt', 'one\n')
		const second = commit('a2.txt', 'two\n')

		// A commit checked out leaves no branch current; a branch made there.
		await a.call('git.checkoutCommit', { rev: first })
		assert.equal((await a.call('git.branches')).current, undefined, 'none current')
		await a.call('git.createBranch', { name: 'from-first', at: first })
		assert.equal((await a.call('git.branches')).current, 'from-first')
		assert.ok(!existsSync(join(root, 'a2.txt')))

		// The second commit's change cherry-picked here, then reverted.
		await a.call('git.cherryPick', { rev: second })
		assert.equal(readFileSync(join(root, 'a2.txt'), 'utf8'), 'two\n')
		await a.call('git.revert', { rev: 'HEAD' })
		assert.ok(!existsSync(join(root, 'a2.txt')))
		assert.match(git('log', '-1', '--format=%s').toString(), /^Revert/)

		// Reset back to the first commit, the changes kept staged.
		await a.call('git.reset', { rev: first, mode: 'soft' })
		assert.equal(git('rev-parse', 'HEAD').toString().trim(), first)
		await a.call('git.reset', { rev: first, mode: 'hard' })
		await assert.rejects(a.call('git.reset', { rev: first, mode: 'sideways' }))
		await assert.rejects(a.call('git.cherryPick', { rev: '--abort' }), 'never an option')

		// Merged and rebased onto the other branch; renamed; deleted.
		await a.call('git.merge', { branch: 'acts' })
		assert.equal(readFileSync(join(root, 'a2.txt'), 'utf8'), 'two\n')
		await a.call('git.renameBranch', { from: 'from-first', to: 'renamed' })
		assert.equal((await a.call('git.branches')).current, 'renamed')
		await a.call('git.checkout', { name: 'acts' })
		await a.call('git.deleteBranch', { name: 'renamed' })
		assert.ok(!(await a.call('git.branches')).local.some((b: any) => b.name === 'renamed'))
		await a.call('git.createBranch', { name: 'later', at: first })
		commit('a3.txt', 'three\n')
		await a.call('git.rebase', { onto: 'acts' })
		assert.ok(existsSync(join(root, 'a2.txt')) && existsSync(join(root, 'a3.txt')))
		await a.call('git.checkout', { name: 'acts' })
		await assert.rejects(a.call('git.deleteBranch', { name: 'later' }), 'not merged')
		await a.call('git.deleteBranch', { name: 'later', force: true })
		git('checkout', '-q', 'main')
	} finally {
		a.close()
	}
})

test('the log narrowed by text in the message, by author and by date', async () => {
	const a = new Client()
	try {
		const commit = (name: string, subject: string, author: string) => {
			writeFileSync(join(root, name), subject)
			git('add', name)
			execFileSync('git', ['-C', root, 'commit', '-q', '-m', subject], {
				env: { ...process.env, GIT_AUTHOR_NAME: author, GIT_AUTHOR_EMAIL: `${author}@x` },
			})
		}
		commit('f1.txt', 'Fix the Rounding', 'ada')
		commit('f2.txt', 'Add totals', 'bob')
		const subjects = async (filter: object) =>
			(await a.call('git.log', { ref: 'HEAD', max: 50, ...filter })).commits.map((c: any) => c.subject)
		assert.deepEqual(await subjects({ text: 'rounding' }), ['Fix the Rounding'], 'any case')
		assert.deepEqual(await subjects({ text: 'Add', author: 'bob' }), ['Add totals'])
		assert.deepEqual(await subjects({ author: 'nobody' }), [])
		assert.deepEqual(await subjects({ since: '2099-12-31' }), [], 'nothing since')
		assert.deepEqual(await subjects({ text: '--all' }), [], 'never an option')
	} finally {
		a.close()
	}
})

test('reading git state is not announced as a change to it', async () => {
	const a = new Client()
	try {
		writeFileSync(join(root, 'touched.txt'), 'x\n')
		git('add', 'touched.txt')
		await new Promise((r) => setTimeout(r, 600))
		a.events.length = 0
		for (let i = 0; i < 3; i++) await a.call('git.status')
		await a.call('git.show', { path: 'touched.txt', from: 'index' })
		await new Promise((r) => setTimeout(r, 600))
		assert.deepEqual(a.events.filter((e) => e.event === 'git.changed'), [])
	} finally {
		a.close()
	}
})

test('a tab working in another folder, searching it', async () => {
	mkdirSync(join(root, 'sub', 'deep'), { recursive: true })
	writeFileSync(join(root, 'sub', 'one.go'), 'package sub\n\nfunc FindMe() {}\n')
	writeFileSync(join(root, 'sub', 'deep', 'two.go'), 'package deep\n// findme too\n')
	writeFileSync(join(root, 'top.txt'), 'FindMe outside\n')
	const a = new Client()
	try {
		await assert.rejects(a.call('hello', { root: 'sub' }), /absolute/)
		await assert.rejects(a.call('hello', { root: join(root, 'missing') }), /does not exist/)
		const { service: _, ...sub } = await a.call('hello', { root: join(root, 'sub') })
		assert.deepEqual(sub, {
			root: join(root, 'sub'),
			home: root,
			settings: join(dir, '.config', 'hangar', 'code.json'),
			trusted: true,
		})
		const list = await a.call('fs.list', { path: '.' })
		assert.deepEqual(list.map((e: any) => e.name), ['deep', 'one.go'])

		// Git's paths are the folder's, and only what is within it.
		const st = await a.call('git.status')
		const paths = st.changes.map((c: any) => c.path).sort()
		assert.deepEqual(paths, ['deep/two.go', 'one.go'])

		const { files } = await a.call('search.files')
		assert.deepEqual(files, ['deep/two.go', 'one.go'])

		const found = await a.call('search.text', { query: 'findme' })
		assert.deepEqual(
			found.matches.map((m: any) => [m.path, m.line, m.text.slice(m.ranges[0][0], m.ranges[0][1])]).sort(),
			[
				['deep/two.go', 2, 'findme'],
				['one.go', 3, 'FindMe'],
			],
		)
		const exact = await a.call('search.text', { query: 'FindMe', caseSensitive: true, mask: '*.go, !deep/*' })
		assert.deepEqual(exact.matches.map((m: any) => m.path), ['one.go'])
		const re = await a.call('search.text', { query: 'func \\w+\\(', regex: true })
		assert.deepEqual(re.matches.map((m: any) => m.text), ['func FindMe() {}'])

		assert.equal((await a.call('fs.read', { path: 'one.go' })).text, 'package sub\n\nfunc FindMe() {}\n')
	} finally {
		a.close()
		rmSync(join(root, 'sub'), { recursive: true })
		rmSync(join(root, 'top.txt'))
	}
})

test('settings are shared by every tab, in the home directory', async () => {
	const a = new Client()
	const b = new Client()
	try {
		await a.call('hello')
		await b.call('hello')
		assert.deepEqual(await a.call('settings.get'), {})
		await a.call('settings.set', { settings: { toolWindows: { changes: 'left' } } })
		assert.deepEqual(await b.call('settings.get'), { toolWindows: { changes: 'left' } })
		await until('the change announced', () => b.events.some((e) => e.event === 'settings.changed'))
		assert.deepEqual(JSON.parse(readFileSync(join(dir, '.config', 'hangar', 'code.json'), 'utf8')), {
			toolWindows: { changes: 'left' },
		})
		await assert.rejects(a.call('settings.set', { settings: [1] }), /object/)
	} finally {
		a.close()
		b.close()
	}
})

test('a file moved without git is a rename', async () => {
	writeFileSync(join(root, 'r.txt'), 'some\nlines\nhere\n')
	git('add', 'r.txt')
	git('commit', '-q', '-m', 'r')
	const a = new Client()
	try {
		await a.call('hello')
		renameSync(join(root, 'r.txt'), join(root, 'moved.txt'))
		const st = await a.call('git.status')
		assert.deepEqual(
			st.changes.filter((c: any) => c.path === 'moved.txt' || c.path === 'r.txt'),
			[{ index: '.', worktree: 'R', path: 'moved.txt', from: 'r.txt' }],
		)
		// The index is the repository's own, untouched.
		assert.equal(git('status', '--porcelain', '--', 'moved.txt', 'r.txt').toString(), ' D r.txt\n?? moved.txt\n')

		const d = await a.call('git.diff', { path: 'moved.txt' })
		assert.equal(d.head, 'some\nlines\nhere\n')
		assert.equal(d.from, 'r.txt')

		await a.call('git.stage', { path: 'moved.txt' })
		const staged = (await a.call('git.status')).changes.find((c: any) => c.path === 'moved.txt')
		assert.deepEqual(staged, { index: 'R', worktree: '.', path: 'moved.txt', from: 'r.txt' })

		await a.call('git.rollback', { path: 'moved.txt' })
		assert.ok(existsSync(join(root, 'r.txt')))
		assert.ok(!existsSync(join(root, 'moved.txt')))
		assert.equal(git('status', '--porcelain', '--', 'moved.txt', 'r.txt').toString(), '')
	} finally {
		a.close()
	}
})

// A language server runs its folder's code, so the service starts one only
// in a folder the worker's list trusts, or one the person trusts.
test('language servers start only in a trusted folder', async () => {
	const home = mkdtempSync(join(tmpdir(), 'hangar-trust-'))
	const project = join(home, 'project')
	const shared = join(home, 'shared')
	mkdirSync(project)
	mkdirSync(join(shared, 'sub'), { recursive: true })
	const list = join(home, 'trusted-folders.json')
	writeFileSync(list, JSON.stringify(['~/shared']))
	const at = join(home, 'code.sock')
	const svc = spawn(process.env.HANGAR_CODE_BIN!, ['code', '--socket', at, '--root', project, '--trust', list], {
		stdio: 'inherit',
		env: { ...process.env, HOME: home },
	})
	await until('the service to listen', () => existsSync(at))
	const a = new Client(at)
	const b = new Client(at)
	try {
		assert.equal((await a.call('hello')).trusted, false)
		await b.call('hello')
		await a.call('settings.set', {
			settings: { languageServers: { fake: { command: process.execPath, args: [join(import.meta.dirname, 'fake-lsp.mjs')] } } },
		})
		assert.deepEqual(await a.call('lsp.start', { language: 'fake' }), { untrusted: project })

		// A folder in a trusted one is trusted.
		const inside = new Client(at)
		try {
			assert.equal((await inside.call('hello', { root: join(shared, 'sub') })).trusted, true)
		} finally {
			inside.close()
		}

		// Trusted by the person: every tab is told, and the server starts.
		await a.call('trust.grant')
		await until('the other tab to be told', () => b.events.some((e) => e.event === 'trust.changed'))
		assert.deepEqual(await b.call('trust.get'), { trusted: true })
		assert.equal(typeof (await b.call('lsp.start', { language: 'fake' })).server, 'number')
		assert.deepEqual(JSON.parse(readFileSync(join(home, '.local/state/hangar/trusted-folders.json'), 'utf8')), [project])
	} finally {
		a.close()
		b.close()
		svc.kill()
	}
})

test('a language server, shared by tabs and kept across a reload', async () => {
	const a = new Client()
	const b = new Client()
	let reloaded: Client | undefined
	writeFileSync(join(root, 'lsp.fake'), 'one\n')
	const uri = 'file://' + join(root, 'lsp.fake')
	const init = (c: Client, n: number, id: number) =>
		c.sendLsp(n, { jsonrpc: '2.0', id, method: 'initialize', params: { capabilities: {} } })
	const answer = async (c: Client, n: number, id: number) => {
		await until(`answer ${id}`, () => c.lsp.some((m) => m.server === n && m.msg.id === id))
		return c.lsp.find((m) => m.server === n && m.msg.id === id)!.msg
	}
	try {
		await a.call('hello')
		await b.call('hello')
		assert.match((await a.call('lsp.start', { language: 'cobol' })).missing, /no language server for cobol/)

		await a.call('settings.set', {
			settings: { languageServers: { fake: { command: process.execPath, args: [join(import.meta.dirname, 'fake-lsp.mjs')] } } },
		})
		const na = (await a.call('lsp.start', { language: 'fake' })).server
		const started = await b.call('lsp.start', { language: 'fake' })
		assert.equal(started.root, root)
		const nb = started.server

		// One server: both tabs are given its one answer to initialize.
		init(a, na, 1)
		init(b, nb, 7)
		const pid = (await answer(a, na, 1)).result.serverInfo.version
		assert.equal((await answer(b, nb, 7)).result.serverInfo.version, pid)
		// The server's registration is answered by the service, not passed on.
		await until('the registration answered', () => a.lsp.some((m) => m.msg.method === 'test/registered'))
		assert.ok(!a.lsp.some((m) => m.msg.method === 'client/registerCapability'))

		// Each tab's requests are answered to it, under its own ids.
		a.sendLsp(na, { jsonrpc: '2.0', id: 2, method: 'test/echo', params: { from: 'a' } })
		b.sendLsp(nb, { jsonrpc: '2.0', id: 2, method: 'test/echo', params: { from: 'b' } })
		assert.deepEqual((await answer(a, na, 2)).result, { from: 'a' })
		assert.deepEqual((await answer(b, nb, 2)).result, { from: 'b' })

		// What the server is doing: its version, log, and the messages
		// passed, each answer with how long it took.
		const info = await a.call('lsp.info', { language: 'fake' })
		assert.equal(info.running, true)
		assert.equal(info.serverInfo.version, pid)
		assert.equal(info.tabs, 2)
		assert.match(info.log, /fake server starting/)
		const echoed = info.trace.filter((t: any) => t.method === 'test/echo' && t.kind === 'response')
		assert.equal(echoed.length, 2)
		assert.ok(echoed.every((t: any) => t.dir === 'from' && typeof t.ms === 'number'))
		const missing = await a.call('lsp.info', { language: 'cobol' })
		assert.equal(missing.running, false)
		assert.deepEqual(missing.install, [])

		// Both open the shared document; the server is told once, and of an
		// edit once, from the document, whatever the tabs say.
		const doc = await a.open('lsp.fake')
		await until('synced', () => doc.getText('text').toString() === 'one\n')
		for (const [c, n] of [[a, na], [b, nb]] as const) {
			c.sendLsp(n, { jsonrpc: '2.0', method: 'textDocument/didOpen', params: { textDocument: { uri, languageId: 'fake', version: 0, text: 'stale' } } })
		}
		await until('opened', () => a.lsp.some((m) => m.msg.method === 'test/opened'))
		a.sendLsp(na, { jsonrpc: '2.0', method: 'textDocument/didChange', params: { textDocument: { uri, version: 1 }, contentChanges: [{ text: 'from a' }] } })
		doc.getText('text').insert(0, 'zero ')
		await until('the edit told', () => a.lsp.some((m) => m.msg.method === 'test/edited'))
		await new Promise((r) => setTimeout(r, 200))
		const opened = a.lsp.filter((m) => m.msg.method === 'test/opened')
		const edits = a.lsp.filter((m) => m.msg.method === 'test/edited')
		assert.equal(opened.length, 1)
		assert.equal(opened[0].msg.params.text, 'one\n')
		assert.deepEqual(edits.map((m) => m.msg.params.text), ['zero one\n'])

		// Files changed on disk are told to the server.
		writeFileSync(join(root, 'lsp-touched.txt'), 'x')
		await until('the change told', () => b.lsp.some((m) => m.msg.method === 'test/changed'))

		// A reload is a new connection; the server it finds is the same one.
		a.close()
		reloaded = new Client()
		await reloaded.call('hello')
		const nr = (await reloaded.call('lsp.start', { language: 'fake' })).server
		init(reloaded, nr, 1)
		assert.equal((await answer(reloaded, nr, 1)).result.serverInfo.version, pid)

		// Restarting stops it for every tab, each told why.
		await reloaded.call('lsp.restart', { language: 'fake' })
		await until('told of the restart', () =>
			b.events.some((e) => e.event === 'lsp.exited' && e.params.server === nb && e.params.why === 'restarted'),
		)
		assert.equal((await b.call('lsp.info', { language: 'fake' })).running, false)
	} finally {
		a.close()
		b.close()
		reloaded?.close()
		rmSync(join(root, 'lsp-touched.txt'), { force: true })
		rmSync(join(root, 'lsp.fake'), { force: true })
		await new Promise((r) => setTimeout(r, 100))
	}
})

test('a file changed on disk just after its last window left is edited without doubling', async () => {
	const file = join(root, 'left.txt')
	writeFileSync(file, 'one\ntwo\n')
	const a = new Client()
	const b = new Client()
	try {
		await a.call('hello')
		const da = await a.open('left.txt')
		await until('the file to load', () => da.getText('text').toString() === 'one\ntwo\n')
		da.getText('text').insert(0, 'first\n')
		await until('the edit to reach the disk', () => readFileSync(file, 'utf8') === 'first\none\ntwo\n')
		a.close()
		// Put back on disk as git checkout does, a new file renamed over
		// it, while the service still holds the document.
		writeFileSync(file + '.new', 'one\ntwo\n')
		renameSync(file + '.new', file)
		await new Promise((r) => setTimeout(r, 300))
		await b.call('hello')
		const db = await b.open('left.txt')
		await until('the second window to load', () => db.getText('text').toString() === 'one\ntwo\n')
		db.getText('text').insert(0, 'second\n')
		await until('the edit to reach the disk', () => readFileSync(file, 'utf8') !== 'one\ntwo\n')
		await new Promise((r) => setTimeout(r, 500))
		assert.equal(readFileSync(file, 'utf8'), 'second\none\ntwo\n')
		assert.equal(db.getText('text').toString(), 'second\none\ntwo\n')
	} finally {
		a.close()
		b.close()
		rmSync(file, { force: true })
	}
})

test('a language server that exits while no tab uses it is started afresh for the next', async () => {
	const settings = { languageServers: { fake: { command: process.execPath, args: [join(import.meta.dirname, 'fake-lsp.mjs')] } } }
	// The server's pid, from its answer to initialize.
	const pidOf = async (c: Client) => {
		const n = (await c.call('lsp.start', { language: 'fake' })).server
		c.sendLsp(n, { jsonrpc: '2.0', id: 1, method: 'initialize', params: { capabilities: {} } })
		await until('initialized', () => c.lsp.some((m) => m.server === n && m.msg.id === 1))
		return Number(c.lsp.find((m) => m.server === n && m.msg.id === 1)!.msg.result.serverInfo.version)
	}
	const a = new Client()
	const b = new Client()
	try {
		await a.call('hello')
		await a.call('settings.set', { settings })
		const pid = await pidOf(a)
		// The server is kept for the next tab, and exits meanwhile.
		a.close()
		await new Promise((r) => setTimeout(r, 200))
		process.kill(pid)
		await b.call('hello')
		let running = true
		for (let i = 0; running && i < 50; i++) {
			running = (await b.call('lsp.info', { language: 'fake' })).running
			if (running) await new Promise((r) => setTimeout(r, 100))
		}
		assert.equal(running, false, 'the exit is noticed')
		assert.notEqual(await pidOf(b), pid)
	} finally {
		await b.call('lsp.restart', { language: 'fake' }).catch(() => {})
		a.close()
		b.close()
	}
})

test('docker: containers, actions, logs and changes', async () => {
	// A fake Docker Engine: one container, one image; starting the
	// container is reported as an event; its logs are framed as Docker
	// frames a container without a TTY's.
	const asked: string[] = []
	let events: import('node:http').ServerResponse | undefined
	const frame = (stream: number, text: string) => {
		const body = Buffer.from(text)
		const hdr = Buffer.alloc(8)
		hdr[0] = stream
		hdr.writeUInt32BE(body.length, 4)
		return Buffer.concat([hdr, body])
	}
	const id = 'a'.repeat(64)
	const engine = createServer((req, res) => {
		const url = req.url ?? ''
		asked.push(`${req.method} ${url.split('?')[0]}`)
		const send = (v: unknown) => res.end(JSON.stringify(v))
		if (url.startsWith('/v1.41/containers/json')) {
			send([{ Id: id, Names: ['/web-1'], Image: 'nginx', State: 'running', Status: 'Up 2 minutes', Created: 1, Command: 'nginx -g daemon off;',
				Ports: [{ IP: '0.0.0.0', PrivatePort: 80, PublicPort: 8080, Type: 'tcp' }, { IP: '::', PrivatePort: 80, PublicPort: 8080, Type: 'tcp' }],
				Mounts: [{ Type: 'volume', Name: 'shop_data', Destination: '/data' }],
				NetworkSettings: { Networks: { shop_default: {} } },
				Labels: { 'com.docker.compose.project': 'shop', 'com.docker.compose.service': 'web',
					'com.docker.compose.project.working_dir': '/home/dev/shop',
					'com.docker.compose.project.config_files': '/home/dev/shop/compose.yaml,/home/dev/shop/compose.dev.yaml' } }])
		} else if (url.startsWith('/v1.41/volumes') && req.method === 'GET') {
			send({ Volumes: [
				{ Name: 'shop_data', Driver: 'local', Mountpoint: '/var/lib/docker/volumes/shop_data/_data', CreatedAt: '2026-11-01T10:00:00Z',
					Labels: { 'com.docker.compose.project': 'shop' } },
				{ Name: 'cache', Driver: 'local', Mountpoint: '/var/lib/docker/volumes/cache/_data', CreatedAt: '2026-11-02T10:00:00Z', Labels: null },
			] })
		} else if (url.startsWith('/v1.41/networks') && req.method === 'GET') {
			send([
				{ Id: 'c'.repeat(64), Name: 'shop_default', Driver: 'bridge', Scope: 'local', Labels: { 'com.docker.compose.project': 'shop' } },
				{ Id: 'd'.repeat(64), Name: 'bridge', Driver: 'bridge', Scope: 'local', Labels: {} },
			])
		} else if (req.method === 'DELETE' && (url === '/v1.41/volumes/cache' || url === `/v1.41/networks/${'c'.repeat(64)}`)) {
			res.statusCode = 204
			res.end()
		} else if (url.startsWith('/v1.41/images/json')) {
			send([{ Id: 'sha256:' + 'b'.repeat(64), RepoTags: ['nginx:latest'], Size: 1000, Created: 2, Containers: 1 }])
		} else if (url === `/v1.41/containers/${id}/restart`) {
			res.statusCode = 204
			res.end()
			events?.write(JSON.stringify({ Type: 'container', Action: 'restart' }) + '\n')
		} else if (url === `/v1.41/containers/${id}/json`) {
			send({ Config: { Tty: false } })
		} else if (url.startsWith(`/v1.41/containers/${id}/logs`)) {
			res.write(Buffer.concat([frame(1, 'hello '), frame(2, 'from stderr\n')]))
			setTimeout(() => res.write(frame(1, 'later\n')), 50)
		} else if (url.startsWith('/v1.41/events')) {
			events = res
			res.write('')
		} else {
			res.statusCode = 404
			send({ message: 'no such thing' })
		}
	})
	await new Promise<void>((r) => engine.listen(dockerSock, r))
	const a = new Client()
	try {
		await a.call('hello')
		const o = await a.call('docker.overview')
		assert.equal(o.available, true)
		assert.deepEqual(o.containers, [
			{ id, name: 'web-1', image: 'nginx', state: 'running', status: 'Up 2 minutes', ports: ['8080→80/tcp'],
				created: 1, command: 'nginx -g daemon off;', project: 'shop', service: 'web', workingDir: '/home/dev/shop',
				configFiles: ['/home/dev/shop/compose.yaml', '/home/dev/shop/compose.dev.yaml'] },
		])
		assert.deepEqual(o.images.map((i: any) => i.tags), [['nginx:latest']])
		// Volumes and networks, with the containers using each; Docker's
		// own networks first.
		assert.deepEqual(o.volumes, [
			{ name: 'cache', driver: 'local', mountpoint: '/var/lib/docker/volumes/cache/_data', created: '2026-11-02T10:00:00Z', containers: [] },
			{ name: 'shop_data', driver: 'local', mountpoint: '/var/lib/docker/volumes/shop_data/_data', created: '2026-11-01T10:00:00Z',
				project: 'shop', containers: ['web-1'] },
		])
		assert.deepEqual(o.networks, [
			{ id: 'd'.repeat(64), name: 'bridge', driver: 'bridge', scope: 'local', containers: [], builtin: true },
			{ id: 'c'.repeat(64), name: 'shop_default', driver: 'bridge', scope: 'local', project: 'shop', containers: ['web-1'], builtin: false },
		])
		await a.call('docker.removeVolume', { name: 'cache' })
		await a.call('docker.removeNetwork', { id: 'c'.repeat(64) })
		assert.ok(asked.includes('DELETE /v1.41/volumes/cache'))
		assert.ok(asked.includes(`DELETE /v1.41/networks/${'c'.repeat(64)}`))
		await assert.rejects(a.call('docker.removeVolume', { name: '../x' }), /not a volume/)
		await assert.rejects(a.call('docker.removeNetwork', { id: 'bridge' }), /not a network/)

		await until('events watched', () => events !== undefined)
		await a.call('docker.act', { id, action: 'restart' })
		await until('the change announced', () => a.events.some((e) => e.event === 'docker.changed'))
		await assert.rejects(a.call('docker.act', { id, action: 'explode' }), /no such action/)
		// A project's action is each of its containers'.
		const before = asked.length
		await a.call('docker.project', { project: 'shop', action: 'restart' })
		assert.ok(asked.slice(before).includes(`POST /v1.41/containers/${id}/restart`))
		await assert.rejects(a.call('docker.project', { project: '../x', action: 'stop' }), /not a Compose project/)
		await assert.rejects(a.call('docker.act', { id: '../x', action: 'stop' }), /not a container/)

		const { stream } = await a.call('docker.logs', { id, tail: 10 })
		const text = () => a.events.filter((e) => e.event === 'docker.log' && e.params.stream === stream).map((e) => e.params.text).join('')
		await until('the logs', () => text() === 'hello from stderr\nlater\n')
		await a.call('docker.logsStop', { stream })
	} finally {
		a.close()
		engine.closeAllConnections()
		await new Promise((r) => engine.close(r))
	}
	// With no engine, Docker is said to be missing, not an error.
	const b = new Client()
	try {
		await b.call('hello')
		const o = await b.call('docker.overview')
		assert.equal(o.available, false)
		assert.match(o.why, /not running/)
	} finally {
		b.close()
	}
})

test("a branch's changes since it left main", async () => {
	const repo = join(dir, 'branchy')
	const g = (...args: string[]) => execFileSync('git', ['-C', repo, ...args]).toString()
	execFileSync('git', ['init', '-q', '-b', 'main', repo])
	writeFileSync(join(repo, 'kept.txt'), 'kept\n')
	writeFileSync(join(repo, 'old.txt'), 'one\ntwo\nthree\nfour\n')
	g('add', '.')
	g('commit', '-q', '-m', 'base')
	g('checkout', '-q', '-b', 'feature')
	writeFileSync(join(repo, 'kept.txt'), 'kept, changed\n')
	g('commit', '-q', '-am', 'change kept')
	g('mv', 'old.txt', 'new.txt')
	g('commit', '-q', '-m', 'rename')
	// main moves on after the branch left it; that is not the branch's.
	g('checkout', '-q', 'main')
	writeFileSync(join(repo, 'mainonly.txt'), 'x\n')
	g('add', '.')
	g('commit', '-q', '-m', 'main moves on')
	g('checkout', '-q', 'feature')
	// Not committed: an edit, and a file git does not know.
	writeFileSync(join(repo, 'new.txt'), 'one\ntwo\nthree\nfour\nfive\n')
	writeFileSync(join(repo, 'fresh.txt'), 'fresh\n')
	// And moved without git.
	renameSync(join(repo, 'kept.txt'), join(repo, 'moved.txt'))

	const a = new Client()
	try {
		await a.call('hello', { root: repo })
		const bc = await a.call('git.branchChanges', {})
		assert.equal(bc.base, 'main')
		assert.deepEqual(bc.commits.map((c: any) => c.subject), ['rename', 'change kept'])
		assert.deepEqual(bc.changes, [
			{ path: 'fresh.txt', status: 'A' },
			{ path: 'moved.txt', status: 'R', from: 'kept.txt' },
			{ path: 'new.txt', status: 'R', from: 'old.txt' },
		])
		// Blame: the renamed file's lines were committed in the base, its last
		// line is not committed yet.
		const blame = await a.call('git.blame', { path: 'new.txt' })
		assert.equal(blame.lines.length, 5)
		assert.equal(blame.commits[blame.lines[0]].summary, 'base')
		assert.equal(blame.lines[4], '0'.repeat(40))
		const d = await a.call('git.diff', { path: 'new.txt', against: bc.mergeBase, from: 'old.txt' })
		assert.equal(d.head, 'one\ntwo\nthree\nfour\n')
		assert.equal(d.working, 'one\ntwo\nthree\nfour\nfive\n')
		assert.equal(d.from, 'old.txt')
		assert.equal((await a.call('git.diff', { path: 'new.txt' })).from, undefined)
		await assert.rejects(a.call('git.diff', { path: 'new.txt', against: '--output=x' }), /not a revision/)

		// The history: every branch's, children before parents, with what
		// names each commit.
		g('tag', 'v1', 'main~1')
		const log = await a.call('git.log', {})
		assert.equal(log.more, false)
		const subjects = log.commits.map((c: any) => c.subject)
		assert.deepEqual(new Set(subjects), new Set(['base', 'change kept', 'rename', 'main moves on']))
		assert.equal(subjects.at(-1), 'base')
		const byName = Object.fromEntries(log.commits.map((c: any) => [c.subject, c]))
		assert.deepEqual(byName['rename'].refs, [{ name: 'feature', kind: 'head' }])
		assert.deepEqual(byName['main moves on'].refs, [{ name: 'main', kind: 'branch' }])
		assert.deepEqual(byName['base'].refs, [{ name: 'v1', kind: 'tag' }])
		assert.deepEqual(byName['change kept'].parents, [byName['base'].hash])
		const page = await a.call('git.log', { ref: 'feature', skip: 1, max: 1 })
		assert.deepEqual(page.commits.map((c: any) => c.subject), ['change kept'])
		assert.equal(page.more, true)
		await assert.rejects(a.call('git.log', { ref: '--output=x' }), /not a revision/)

		// A commit in full, and a file's diff in it.
		const info = await a.call('git.commitInfo', { hash: byName['rename'].hash })
		assert.equal(info.message, 'rename')
		assert.deepEqual(info.files, [{ path: 'new.txt', status: 'R', from: 'old.txt' }])
		const first = await a.call('git.commitInfo', { hash: byName['base'].hash })
		assert.deepEqual(first.files.map((f: any) => f.path), ['kept.txt', 'old.txt'])
		const cd = await a.call('git.diff', {
			path: 'kept.txt',
			against: `${byName['change kept'].hash}^`,
			to: byName['change kept'].hash,
		})
		assert.equal(cd.head, 'kept\n')
		assert.equal(cd.working, 'kept, changed\n')
	} finally {
		a.close()
	}
})

test('binary files: told from text, read in parts, compared as bytes', async () => {
	const repo = join(dir, 'binary')
	const g = (...args: string[]) => execFileSync('git', ['-C', repo, ...args]).toString()
	execFileSync('git', ['init', '-q', '-b', 'main', repo])
	const png = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 1, 2, 3])
	writeFileSync(join(repo, 'pic.png'), png)
	writeFileSync(join(repo, 'note.txt'), 'text\n')
	g('add', '.')
	g('commit', '-q', '-m', 'files')
	writeFileSync(join(repo, 'pic.png'), Buffer.concat([png, Buffer.from([4, 5])]))

	const a = new Client()
	try {
		await a.call('hello', { root: repo })
		const probe = await a.call('fs.probe', { path: 'pic.png' })
		assert.equal(probe.size, 17)
		assert.equal(probe.binary, true)
		assert.equal(probe.writable, true)
		assert.equal((await a.call('fs.probe', { path: 'note.txt' })).binary, false)
		const part = await a.call('fs.bytes', { path: 'pic.png', offset: 12, length: 100 })
		assert.equal(part.size, 17)
		assert.equal(part.offset, 12)
		assert.deepEqual([...Buffer.from(part.data, 'base64')], [1, 2, 3, 4, 5])

		// Bytes written over in place, to the version they were made to.
		const patched = await a.call('fs.patch', {
			path: 'pic.png',
			version: probe.version,
			runs: [{ offset: 12, data: Buffer.from([0xaa, 0xbb]).toString('base64') }],
		})
		assert.notEqual(patched.version, probe.version)
		assert.deepEqual([...readFileSync(join(repo, 'pic.png')).subarray(12)], [0xaa, 0xbb, 3, 4, 5])
		// Not to an older one, nor past the file's end.
		await assert.rejects(
			a.call('fs.patch', { path: 'pic.png', version: probe.version, runs: [{ offset: 0, data: 'AA==' }] }),
			/changed on disk/,
		)
		await assert.rejects(
			a.call('fs.patch', { path: 'pic.png', version: patched.version, runs: [{ offset: 17, data: 'AA==' }] }),
			/outside the file/,
		)
		writeFileSync(join(repo, 'pic.png'), Buffer.concat([png, Buffer.from([4, 5])]))

		const d = await a.call('git.diff', { path: 'pic.png' })
		assert.equal(d.binary, true)
		assert.equal(d.head, '')
		const before = await a.call('git.blob', { rev: 'HEAD', path: 'pic.png' })
		assert.equal(before.size, 15)
		assert.deepEqual(Buffer.from(before.data, 'base64'), png)
		assert.deepEqual(await a.call('git.blob', { rev: 'HEAD', path: 'missing.png' }), { size: 0, data: '' })
		await assert.rejects(a.call('git.blob', { rev: '--output=x', path: 'pic.png' }), /not a revision/)
	} finally {
		a.close()
	}
})

test('a link is the file it leads to, as the editor shows it', async () => {
	const a = new Client()
	try {
		mkdirSync(join(root, 'docs'))
		writeFileSync(join(root, 'AGENTS.md'), 'one\ntwo\n')
		symlinkSync('AGENTS.md', join(root, 'CLAUDE.md'))
		symlinkSync('docs', join(root, 'docslink'))
		writeFileSync(join(root, 'docs', 'd.txt'), 'doc\n')
		git('add', 'AGENTS.md', 'CLAUDE.md', 'docslink', 'docs/d.txt')
		git('commit', '-q', '-m', 'links')

		// What the editor compares a link with is its target's, not the
		// name the link holds; through a linked directory too.
		assert.equal((await a.call('git.show', { path: 'CLAUDE.md', from: 'HEAD' })).text, 'one\ntwo\n')
		assert.equal((await a.call('git.show', { path: 'docslink/d.txt', from: 'index' })).text, 'doc\n')
		const blame = await a.call('git.blame', { path: 'CLAUDE.md' })
		assert.equal(blame.lines.length, 2)

		// The link and its target, open together, are one document.
		const link = await a.open('CLAUDE.md')
		const target = await a.open('AGENTS.md')
		await until('both to load', () =>
			link.getText('text').toString() === 'one\ntwo\n' && target.getText('text').toString() === 'one\ntwo\n',
		)
		link.getText('text').insert(0, 'zero\n')
		await until('the edit to reach the target', () => target.getText('text').toString() === 'zero\none\ntwo\n')
		await until('the edit to reach the disk', () => readFileSync(join(root, 'AGENTS.md'), 'utf8') === 'zero\none\ntwo\n')
		assert.equal(readlinkSync(join(root, 'CLAUDE.md')), 'AGENTS.md')
		assert.deepEqual((await a.call('git.status')).changes.map((c: any) => c.path), ['AGENTS.md'])

		// Staging part of it through the link stages the target, and leaves
		// the link a link.
		await a.call('git.setIndex', { path: 'CLAUDE.md', content: 'zero\none\ntwo\n' })
		assert.equal(git('show', ':AGENTS.md').toString(), 'zero\none\ntwo\n')
		assert.match(git('ls-files', '-s', 'CLAUDE.md').toString(), /^120000 /)

		// A link changed is compared as git compares it: the name it holds.
		rmSync(join(root, 'CLAUDE.md'))
		symlinkSync('docs/d.txt', join(root, 'CLAUDE.md'))
		const diff = await a.call('git.diff', { path: 'CLAUDE.md' })
		assert.deepEqual([diff.head, diff.working], ['AGENTS.md', 'docs/d.txt'])
		git('checkout', '--', 'CLAUDE.md')
		git('reset', '-q', '--hard')
	} finally {
		a.close()
	}
})

test('copying, moving, the trash, uploads and downloads', async () => {
	const a = new Client()
	const at = (p: string) => join(root, 'ops', p)
	try {
		mkdirSync(at('src/inner'), { recursive: true })
		mkdirSync(at('dst'))
		writeFileSync(at('src/one.txt'), 'one')
		writeFileSync(at('src/inner/two.txt'), 'two')
		writeFileSync(at('dst/one.txt'), 'theirs')

		// A clash is reported, and nothing done, until the user chooses.
		let r = await a.call('fs.transfer', { op: 'copy', from: ['ops/src/one.txt', 'ops/src/inner'], to: 'ops/dst', clash: 'ask' })
		assert.deepEqual(r, { done: [], clashes: ['one.txt'] })
		assert.equal(existsSync(at('dst/inner')), false)
		r = await a.call('fs.transfer', { op: 'copy', from: ['ops/src/one.txt', 'ops/src/inner'], to: 'ops/dst', clash: 'rename' })
		assert.deepEqual(r.done.map((d: any) => d.to), ['ops/dst/one copy.txt', 'ops/dst/inner'])
		assert.equal(readFileSync(at('dst/one.txt'), 'utf8'), 'theirs')
		assert.equal(readFileSync(at('dst/inner/two.txt'), 'utf8'), 'two')

		// Copied onto itself, a duplicate beside it; moved onto itself, nothing.
		r = await a.call('fs.transfer', { op: 'copy', from: ['ops/src/one.txt'], to: 'ops/src', clash: 'ask' })
		assert.deepEqual(r.done, [{ from: 'ops/src/one.txt', to: 'ops/src/one copy.txt' }])
		r = await a.call('fs.transfer', { op: 'move', from: ['ops/src/one.txt'], to: 'ops/src', clash: 'ask' })
		assert.deepEqual(r.done, [])

		// Moved, under a new name; a folder not into itself.
		r = await a.call('fs.transfer', { op: 'move', from: ['ops/src/one copy.txt'], to: 'ops/dst', clash: 'ask', name: 'moved.txt' })
		assert.deepEqual(r.done, [{ from: 'ops/src/one copy.txt', to: 'ops/dst/moved.txt' }])
		await assert.rejects(a.call('fs.transfer', { op: 'move', from: ['ops/src'], to: 'ops/src/inner', clash: 'ask' }), /inside itself/)
		r = await a.call('fs.transfer', { op: 'move', from: ['ops/dst/one.txt'], to: 'ops/src', clash: 'replace' })
		assert.equal(readFileSync(at('src/one.txt'), 'utf8'), 'theirs')

		// The trash, and back.
		const t = await a.call('fs.trash', { paths: ['ops/src/one.txt', 'ops/dst/inner'] })
		assert.deepEqual(t.map((x: any) => x.path), ['ops/src/one.txt', 'ops/dst/inner'])
		assert.equal(existsSync(at('src/one.txt')), false)
		const info = readFileSync(join(dir, '.local/share/Trash/info', `${t[0].id}.trashinfo`), 'utf8')
		assert.match(info, /^\[Trash Info\]\nPath=.*\/ops\/src\/one\.txt\nDeletionDate=/)
		await a.call('fs.restore', { items: t })
		assert.equal(readFileSync(at('src/one.txt'), 'utf8'), 'theirs')
		assert.equal(readFileSync(at('dst/inner/two.txt'), 'utf8'), 'two')

		// An upload in parts, put in place whole.
		const token = await a.call('fs.uploadStart', { path: 'ops/up/new.bin' })
		await a.call('fs.uploadWrite', { token, data: Buffer.from('hello ').toString('base64') })
		assert.equal(existsSync(at('up/new.bin')), false)
		await a.call('fs.uploadWrite', { token, data: Buffer.from('world').toString('base64') })
		assert.equal(await a.call('fs.uploadEnd', { token, replace: false }), 'ops/up/new.bin')
		assert.equal(readFileSync(at('up/new.bin'), 'utf8'), 'hello world')
		const again = await a.call('fs.uploadStart', { path: 'ops/up/new.bin' })
		await assert.rejects(a.call('fs.uploadEnd', { token: again, replace: false }), /already exists/)

		// A download: a folder and a file, zipped.
		chmodSync(at('src/inner/two.txt'), 0o755)
		const z = await a.call('fs.zip', { paths: ['ops/src', 'ops/up/new.bin'] })
		// Read back by another zip reader: Python's.
		const read = JSON.parse(
			execFileSync('python3', [
				'-c',
				`import json, sys, zipfile
z = zipfile.ZipFile(sys.argv[1])
assert z.testzip() is None
print(json.dumps({'names': z.namelist(), 'two': z.read('src/inner/two.txt').decode(), 'mode': z.getinfo('src/inner/two.txt').external_attr >> 16}))`,
				z.path,
			]).toString(),
		)
		assert.deepEqual(read.names, ['src/', 'src/inner/', 'src/inner/two.txt', 'src/one.txt', 'new.bin'])
		assert.equal(read.two, 'two')
		assert.equal(read.mode & 0o777, 0o755)
		const bytes = await a.call('fs.bytes', { path: z.path, offset: 0, length: 4 })
		assert.equal(Buffer.from(bytes.data, 'base64').readUInt32LE(0), 0x04034b50)
		await a.call('fs.unzip', { path: z.path })
		assert.equal(existsSync(z.path), false)
		// Only a download is removed that way.
		await a.call('fs.unzip', { path: at('src/one.txt') })
		assert.equal(existsSync(at('src/one.txt')), true)
	} finally {
		rmSync(join(root, 'ops'), { recursive: true, force: true })
		a.close()
	}
})

test("permissions, line separators, encodings, and git's ignores", async () => {
	const a = new Client()
	const at = (p: string) => join(root, 'props', p)
	try {
		mkdirSync(at('build'), { recursive: true })
		writeFileSync(at('run.sh'), '#!/bin/sh\n')
		chmodSync(at('run.sh'), 0o644)
		writeFileSync(at('crlf.txt'), 'a\r\nb\r\n')
		writeFileSync(join(root, '.gitignore'), 'props/build/\n')

		let list = await a.call('fs.list', { path: 'props' })
		assert.deepEqual(
			list.map((e: any) => [e.name, !!e.exec, !!e.ignored]),
			[['build', false, true], ['crlf.txt', false, false], ['run.sh', false, false]],
		)
		await a.call('fs.setMode', { path: 'props/run.sh', exec: true })
		assert.equal(statSync(at('run.sh')).mode & 0o777, 0o755)
		await a.call('fs.setMode', { path: 'props/run.sh', writable: false })
		list = await a.call('fs.list', { path: 'props' })
		const run = list.find((e: any) => e.name === 'run.sh')
		assert.equal(run.exec, true)
		assert.equal(run.readonly, true)
		await a.call('fs.setMode', { path: 'props/run.sh', exec: false, writable: true })
		assert.equal(statSync(at('run.sh')).mode & 0o777, 0o644)

		let props = await a.call('fs.textProps', { path: 'props/crlf.txt' })
		assert.deepEqual([props.encoding, props.bom, props.separator], ['UTF-8', false, 'CRLF'])

		// An open document follows a conversion, and saves in the file's new
		// line separators.
		const doc = await a.open('props/crlf.txt')
		await until('the document to load', () => doc.getText('text').toString() === 'a\nb\n')
		props = await a.call('fs.convert', { path: 'props/crlf.txt', separator: 'LF' })
		assert.equal(props.separator, 'LF')
		await new Promise((r) => setTimeout(r, 300))
		doc.getText('text').insert(0, 'z\n')
		await until('the edit to be saved in LF', () => readFileSync(at('crlf.txt'), 'utf8') === 'z\na\nb\n')

		props = await a.call('fs.convert', { path: 'props/crlf.txt', bom: true })
		assert.deepEqual([props.encoding, props.bom], ['UTF-8', true])
		assert.deepEqual([...readFileSync(at('crlf.txt')).subarray(0, 3)], [0xef, 0xbb, 0xbf])
		props = await a.call('fs.convert', { path: 'props/crlf.txt', encoding: 'UTF-16LE' })
		assert.deepEqual([props.encoding, props.bom], ['UTF-16LE', true])
		assert.equal(readFileSync(at('crlf.txt')).subarray(2).toString('utf16le'), 'z\na\nb\n')
		props = await a.call('fs.convert', { path: 'props/crlf.txt', encoding: 'UTF-8' })
		assert.deepEqual([props.encoding, props.bom], ['UTF-8', false])
		assert.equal(readFileSync(at('crlf.txt'), 'utf8'), 'z\na\nb\n')
		// Text ASCII alone holds is UTF-8 as much as ISO-8859-1; é tells them
		// apart.
		writeFileSync(at('latin.txt'), 'café\n')
		props = await a.call('fs.convert', { path: 'props/latin.txt', encoding: 'ISO-8859-1' })
		assert.deepEqual([props.encoding, props.bom], ['ISO-8859-1', false])
		assert.deepEqual([...readFileSync(at('latin.txt'))], [0x63, 0x61, 0x66, 0xe9, 0x0a])
		writeFileSync(at('wide.txt'), '漢\n')
		await assert.rejects(a.call('fs.convert', { path: 'props/wide.txt', encoding: 'ISO-8859-1' }), /cannot hold/)

		// Ignoring: anchored at the top, once.
		await a.call('git.ignore', { path: 'props/run.sh', dir: false })
		await a.call('git.ignore', { path: 'props/run.sh', dir: false })
		assert.equal(readFileSync(join(root, '.gitignore'), 'utf8'), 'props/build/\n/props/run.sh\n')
	} finally {
		rmSync(join(root, 'props'), { recursive: true, force: true })
		rmSync(join(root, '.gitignore'), { force: true })
		a.close()
	}
})

test("a file's history, and finding and replacing in a folder", async () => {
	const a = new Client()
	try {
		mkdirSync(join(root, 'hist/sub'), { recursive: true })
		writeFileSync(join(root, 'hist/h.txt'), 'v1 alpha\n')
		writeFileSync(join(root, 'hist/sub/s.txt'), 'alpha beta\n')
		git('add', 'hist')
		git('commit', '-q', '-m', 'h1')
		writeFileSync(join(root, 'hist/sub/s.txt'), 'alpha gamma\n')
		git('commit', '-q', '-am', 'other')
		writeFileSync(join(root, 'hist/h.txt'), 'v2 alpha\n')
		git('commit', '-q', '-am', 'h2')

		const log = await a.call('git.log', { ref: 'HEAD', skip: 0, max: 10, path: 'hist/h.txt' })
		assert.deepEqual(log.commits.map((c: any) => c.subject), ['h2', 'h1'])
		// The parent is the nearest commit that changed it.
		assert.deepEqual(log.commits[0].parents, [log.commits[1].hash])

		const found = await a.call('search.text', { query: 'alpha', dir: 'hist/sub' })
		assert.deepEqual(found.matches.map((m: any) => m.path), ['hist/sub/s.txt'])
		await assert.rejects(a.call('search.text', { query: 'alpha', dir: '../x' }), /not a folder/)

		const r = await a.call('search.replace', { query: '(\\w+) alpha', regex: true, replacement: '$1 omega', dir: 'hist' })
		assert.deepEqual(r, { files: ['hist/h.txt'], replaced: 1 })
		assert.equal(readFileSync(join(root, 'hist/h.txt'), 'utf8'), 'v2 omega\n')
		const r2 = await a.call('search.replace', { query: 'alpha', replacement: 'delta', paths: ['hist/sub/s.txt'] })
		assert.deepEqual(r2, { files: ['hist/sub/s.txt'], replaced: 1 })
		assert.equal(readFileSync(join(root, 'hist/sub/s.txt'), 'utf8'), 'delta gamma\n')
		git('checkout', '--', 'hist')
	} finally {
		a.close()
	}
})

test('the repositories in a folder: submodules, clones within it, and a folder of clones', async () => {
	const top = join(dir, 'multi')
	const app = join(top, 'app')
	const sh = (cwd: string, ...args: string[]) => execFileSync('git', ['-C', cwd, '-c', 'protocol.file.allow=always', ...args]).toString()
	const repo = (at: string, file: string) => {
		execFileSync('git', ['init', '-q', '-b', 'main', at])
		writeFileSync(join(at, file), 'one\n')
		sh(at, 'add', '.')
		sh(at, 'commit', '-q', '-m', `${file} one`)
	}
	repo(join(top, 'lib'), 'lib.txt')
	repo(app, 'app.txt')
	sh(app, 'submodule', 'add', '-q', '../lib', 'mods/lib')
	sh(app, 'submodule', 'add', '-q', '../lib', 'mods/later')
	sh(app, 'commit', '-q', '-m', 'submodules')
	// One named but not cloned, as a clone without --recurse-submodules
	// leaves it.
	sh(app, 'submodule', 'deinit', '-q', '-f', 'mods/later')
	// A clone of its own inside, which app does not know of.
	repo(join(app, 'tools'), 'tool.txt')

	writeFileSync(join(app, 'app.txt'), 'two\n')
	writeFileSync(join(app, 'tools', 'tool.txt'), 'two\n')
	writeFileSync(join(app, 'mods', 'lib', 'lib.txt'), 'two\n')
	const a = new Client()
	try {
		await a.call('hello', { root: app })
		const st = await a.call('git.status')
		assert.deepEqual(
			st.repos.map((r: any) => [r.path, r.kind, r.parent, !!r.uninitialised]),
			[
				['', 'folder', undefined, false],
				['mods/later', 'submodule', '', true],
				['mods/lib', 'submodule', '', false],
				['tools', 'clone', undefined, false],
			],
		)
		// Each file's change is in its own repository, named from the
		// folder; a submodule with only changes of its own is not one of
		// its parent's.
		const paths = (r: any) => r.changes.map((c: any) => c.path)
		assert.deepEqual(st.repos.map(paths), [['app.txt'], [], ['mods/lib/lib.txt'], ['tools/tool.txt']])
		assert.deepEqual(st.changes.map((c: any) => c.path).sort(), ['app.txt', 'mods/lib/lib.txt', 'tools/tool.txt'])
		assert.equal(st.repos[2].branch, 'main')

		// Staging and committing go to the file's repository.
		await a.call('git.stage', { path: 'mods/lib/lib.txt' })
		assert.match(sh(join(app, 'mods/lib'), 'diff', '--cached', '--name-only'), /^lib.txt$/m)
		await a.call('git.commit', { message: 'lib two', repo: 'mods/lib' })
		assert.equal(sh(join(app, 'mods/lib'), 'log', '-1', '--format=%s').trim(), 'lib two')
		assert.equal(sh(app, 'log', '-1', '--format=%s').trim(), 'submodules')

		// Its commit having moved is a change of app's, compared by commit.
		const after = await a.call('git.status')
		const moved = after.repos[0].changes.find((c: any) => c.path === 'mods/lib')
		assert.deepEqual(moved, { path: 'mods/lib', index: '.', worktree: 'M', submodule: true })
		const was = sh(app, 'rev-parse', 'HEAD:mods/lib').trim()
		const now = sh(join(app, 'mods/lib'), 'rev-parse', 'HEAD').trim()
		assert.deepEqual(await a.call('git.diff', { path: 'mods/lib' }), {
			path: 'mods/lib',
			head: `Subproject commit ${was}\n`,
			working: `Subproject commit ${now}\n`,
		})
		// Staged, with changes of the submodule's own besides, it is staged
		// alone: those are the submodule's to commit.
		writeFileSync(join(app, 'mods/lib/lib.txt'), 'dirty\n')
		await a.call('git.stage', { path: 'mods/lib' })
		const both = (await a.call('git.status')).repos[0].changes.find((c: any) => c.path === 'mods/lib')
		assert.deepEqual([both.index, both.worktree], ['M', '.'])
		await a.call('git.commit', { message: 'move lib' })
		sh(join(app, 'mods/lib'), 'checkout', '-q', '--', 'lib.txt')
		assert.equal(sh(app, 'rev-parse', 'HEAD:mods/lib').trim(), now)

		// A nested clone's file: its diff, its history, its blame.
		const d = await a.call('git.diff', { path: 'tools/tool.txt' })
		assert.deepEqual([d.path, d.head, d.working], ['tools/tool.txt', 'one\n', 'two\n'])
		const log = await a.call('git.log', { repo: 'tools', ref: 'HEAD', skip: 0, max: 10 })
		assert.deepEqual(log.commits.map((c: any) => c.subject), ['tool.txt one'])
		const info = await a.call('git.commitInfo', { repo: 'tools', hash: log.commits[0].hash })
		assert.deepEqual(info.files, [{ path: 'tools/tool.txt', status: 'A' }])
		assert.equal((await a.call('git.blame', { path: 'tools/tool.txt' })).lines.length, 1)
		assert.equal((await a.call('git.branches', { repo: 'tools/tool.txt' })).current, 'main')

		// A commit in a submodule, made elsewhere, is announced.
		a.events.length = 0
		writeFileSync(join(app, 'mods/lib/lib.txt'), 'three\n')
		sh(join(app, 'mods/lib'), 'commit', '-q', '-am', 'lib three')
		await until('a change to the submodule', () => a.events.some((e) => e.event === 'git.changed'))

		// The submodule not cloned is cloned on asking.
		await a.call('git.initSubmodule', { path: 'mods/later' })
		assert.ok(existsSync(join(app, 'mods/later/lib.txt')))
		const later = (await a.call('git.status')).repos.find((r: any) => r.path === 'mods/later')
		assert.equal(later.uninitialised, undefined)

		// A folder in no repository, holding clones: each is found.
		await a.call('hello', { root: top })
		const ws = await a.call('git.status')
		assert.deepEqual(
			ws.repos.map((r: any) => [r.path, r.kind]),
			[
				['app', 'clone'],
				['app/mods/later', 'submodule'],
				['app/mods/lib', 'submodule'],
				['app/tools', 'clone'],
				['lib', 'clone'],
			],
		)
		// The submodule's commit moved again, above.
		assert.deepEqual(ws.changes.map((c: any) => c.path), ['app/app.txt', 'app/mods/lib', 'app/tools/tool.txt'])
		await assert.rejects(a.call('git.branches'), /not a git repository/)
	} finally {
		a.close()
		rmSync(top, { recursive: true, force: true })
	}
})

test('previewing files over HTTP, only under the secret path', async () => {
	const a = new Client()
	try {
		await a.call('hello')
		mkdirSync(join(root, 'site'), { recursive: true })
		writeFileSync(join(root, 'site', 'index.html'), '<link rel=stylesheet href=style.css>hi')
		writeFileSync(join(root, 'site', 'style.css'), 'body{}')
		const { port, secret } = await a.call('preview.start')
		assert.equal((await a.call('preview.start')).port, port)
		const get = (path: string) => fetch(`http://127.0.0.1:${port}${path}`)
		const page = await get(`/${secret}${root}/site/`)
		assert.equal(page.status, 200)
		assert.match(page.headers.get('content-type') ?? '', /text\/html/)
		assert.equal(await page.text(), '<link rel=stylesheet href=style.css>hi')
		const css = await get(`/${secret}${root}/site/style.css`)
		assert.match(css.headers.get('content-type') ?? '', /text\/css/)
		assert.equal((await get(`/${secret}${root}/site/missing.js`)).status, 404)
		assert.equal((await get(`/wrong${root}/site/index.html`)).status, 404)
		assert.equal((await get(`${root}/site/index.html`)).status, 404)
		assert.equal((await get(`/${secret}${root}/site/../site/style.css`)).status, 200)
	} finally {
		a.close()
	}
})

test('the ports the machine listens on, each with its program', async () => {
	const server = createServer()
	await new Promise<void>((done) => server.listen(0, '127.0.0.1', done))
	const port = (server.address() as import('node:net').AddressInfo).port
	const a = new Client()
	try {
		await a.call('hello')
		const ports: { port: number; loopback: boolean; pid?: number; command?: string }[] = await a.call('ports.list')
		const ours = ports.find((p) => p.port === port)
		assert.ok(ours, `${port} among ${JSON.stringify(ports)}`)
		assert.equal(ours.loopback, true, 'on 127.0.0.1 alone')
		assert.equal(ours.pid, process.pid, 'this test listens')
		assert.match(ours.command ?? '', /node/)
		assert.deepEqual(ports.map((p) => p.port), [...ports.map((p) => p.port)].sort((x, y) => x - y), 'in order')
	} finally {
		a.close()
		server.close()
	}
})

test('the workspace: its projects, shared by every tab, and repositories to add', async () => {
	const a = new Client()
	const b = new Client()
	try {
		await a.call('hello')
		await b.call('hello')
		assert.deepEqual(await a.call('workspace.get'), { folders: [root], saved: false })
		const other = join(dir, 'other')
		mkdirSync(join(other, '.git'), { recursive: true })
		assert.deepEqual(await a.call('workspace.set', { folders: [root, other, root] }), {
			folders: [root, other],
			saved: true,
		})
		assert.deepEqual(await b.call('workspace.get'), { folders: [root, other], saved: true })
		await until('the change announced', () => b.events.some((e) => e.event === 'workspace.changed'))
		await assert.rejects(a.call('workspace.set', { folders: ['relative'] }), /absolute/)
		await assert.rejects(a.call('workspace.set', { folders: [join(dir, 'missing')] }), /does not exist/)
		assert.ok((await a.call('workspace.repos')).includes(other))
		// The service's own folder, not left in the list, is gone from it.
		assert.deepEqual(await a.call('workspace.set', { folders: [other] }), { folders: [other], saved: true })
	} finally {
		a.close()
		b.close()
	}
})

test('a file system error is said in words, with its path', async () => {
	const a = new Client()
	try {
		await a.call('hello')
		const missing = join(dir, 'nowhere')
		await assert.rejects(a.call('fs.list', { path: missing }), (e: Error) => e.message === `${missing} does not exist`)
		await assert.rejects(
			a.call('fs.list', { path: join(root, 'a.txt') }),
			(e: Error) => e.message === `${join(root, 'a.txt')} is not a folder`,
		)
	} finally {
		a.close()
	}
})

test('the workspace is a VS Code workspace file, its other settings kept', async () => {
	const a = new Client()
	try {
		await a.call('hello')
		const file = join(dir, 'workspace', 'projects.code-workspace')
		writeFileSync(file, JSON.stringify({ folders: [{ path: root }, { path: '../repo' }], settings: { 'editor.tabSize': 3 } }))
		assert.deepEqual(await a.call('workspace.get'), { folders: [root, root], saved: true })
		await a.call('workspace.set', { folders: [root] })
		assert.deepEqual(JSON.parse(readFileSync(file, 'utf8')), {
			folders: [{ path: root }],
			settings: { 'editor.tabSize': 3 },
		})
	} finally {
		a.close()
	}
})

// A zip archive of the files given, deflated, as an editor extension's
// package is.
function zipOf(files: [string, string][]): Buffer {
	const bodies: Buffer[] = []
	const dir: Buffer[] = []
	let at = 0
	for (const [name, text] of files) {
		const n = Buffer.from(name)
		const data = Buffer.from(text)
		const packed = deflateRawSync(data)
		const crc = crc32(data)
		const local = Buffer.alloc(30)
		local.writeUInt32LE(0x04034b50, 0)
		local.writeUInt16LE(20, 4)
		local.writeUInt16LE(8, 8)
		local.writeUInt32LE(crc, 14)
		local.writeUInt32LE(packed.length, 18)
		local.writeUInt32LE(data.length, 22)
		local.writeUInt16LE(n.length, 26)
		const central = Buffer.alloc(46)
		central.writeUInt32LE(0x02014b50, 0)
		central.writeUInt16LE(20, 4)
		central.writeUInt16LE(20, 6)
		central.writeUInt16LE(8, 10)
		central.writeUInt32LE(crc, 16)
		central.writeUInt32LE(packed.length, 20)
		central.writeUInt32LE(data.length, 24)
		central.writeUInt16LE(n.length, 28)
		central.writeUInt32LE(at, 42)
		const body = Buffer.concat([local, n, packed])
		bodies.push(body)
		dir.push(Buffer.concat([central, n]))
		at += body.length
	}
	const central = Buffer.concat(dir)
	const end = Buffer.alloc(22)
	end.writeUInt32LE(0x06054b50, 0)
	end.writeUInt16LE(files.length, 8)
	end.writeUInt16LE(files.length, 10)
	end.writeUInt32LE(central.length, 12)
	end.writeUInt32LE(at, 16)
	return Buffer.concat([...bodies, central, end])
}

async function eventually<T>(what: string, f: () => Promise<T | undefined>): Promise<T> {
	for (let i = 0; i < 200; i++) {
		const v = await f()
		if (v !== undefined) return v
		await new Promise((r) => setTimeout(r, 50))
	}
	throw new Error(`timed out waiting for ${what}`)
}

test('Go by GoLand: fetched, its terms accepted, started as its extension starts it, and kept up to date', async () => {
	const home = mkdtempSync(join(tmpdir(), 'hangar-goland-'))
	const project = join(home, 'project')
	mkdirSync(project)
	const builds = join(home, '.local/share/hangar/goland-server')
	const platform = `${process.platform === 'darwin' ? 'darwin' : 'linux'}-${process.arch === 'arm64' ? 'arm64' : 'x64'}`
	// The server's builds as JetBrains publishes them: an archive of its
	// folder, with its launcher and its terms beside it.
	const archives = new Map<string, Buffer>()
	const build = (server: string, terms: string) => {
		const stage = mkdtempSync(join(tmpdir(), 'hangar-goland-build-'))
		const top = join(stage, `goland-server-${server}`)
		mkdirSync(join(top, 'bin'), { recursive: true })
		writeFileSync(join(top, 'EULA.txt'), terms)
		const launcher = join(top, 'bin', 'intellij-server')
		writeFileSync(launcher, `#!/bin/sh\nFAKE_BUILD=${server} exec "${process.execPath}" "${join(import.meta.dirname, 'fake-goland.mjs')}" "$@"\n`)
		chmodSync(launcher, 0o755)
		// The router beside it starts the launcher it is given with what
		// follows --.
		const router = join(top, 'bin', 'lsp-router')
		writeFileSync(
			router,
			'#!/bin/sh\nwhile [ "$1" != "--" ]; do\n  if [ "$1" = "--server-launcher" ]; then launcher="$2"; shift; fi\n  shift\ndone\nshift\nFAKE_ROUTED="$launcher" exec "$launcher" "$@"\n',
		)
		chmodSync(router, 0o755)
		execFileSync('tar', ['czf', join(stage, 'server.tar.gz'), '-C', stage, `goland-server-${server}`])
		archives.set(server, readFileSync(join(stage, 'server.tar.gz')))
	}
	// The extension's versions, each naming its server's build.
	const versions = new Map<string, string>()
	let latest = ''
	let geo = 451
	const http = createServer((req, res) => {
		const base = `http://127.0.0.1:${(http.address() as { port: number }).port}`
		const url = req.url ?? ''
		if (url === '/geo') {
			res.writeHead(geo, geo === 451 ? { 'error-message': 'Not here' } : {}).end()
		} else if (url === '/feed/latest') {
			res.setHeader('content-type', 'application/json')
			res.end(JSON.stringify({ version: latest, downloads: { [platform]: `${base}/package/${latest}.vsix` } }))
		} else if (url.startsWith('/package/')) {
			const server = versions.get(url.slice('/package/'.length, -'.vsix'.length))!
			const archive = archives.get(server)!
			const bundle = {
				url: `${base}/server/${server}.tar.gz`,
				version: server,
				archiveName: `goland-server-${server}.tar.gz`,
				sha256: createHash('sha256').update(archive).digest('hex'),
			}
			res.end(zipOf([['extension/package.json', '{}'], ['extension/server-bundle.json', JSON.stringify(bundle)]]))
		} else if (url.startsWith('/server/')) {
			const archive = archives.get(url.slice('/server/'.length, -'.tar.gz'.length))!
			res.writeHead(200, { 'content-length': archive.length }).end(archive)
		} else {
			res.writeHead(404).end()
		}
	})
	await new Promise<void>((r) => http.listen(0, '127.0.0.1', r))
	const base = `http://127.0.0.1:${(http.address() as { port: number }).port}`
	const publish = (version: string, server: string, terms: string) => {
		build(server, terms)
		versions.set(version, server)
		latest = version
	}
	const at = join(home, 'code.sock')
	const { XDG_DATA_HOME: _, ...env } = process.env
	const svc = spawn(process.env.HANGAR_CODE_BIN!, ['code', '--socket', at, '--root', project], {
		stdio: 'inherit',
		env: { ...env, HOME: home, HANGAR_GOLAND_FEED: `${base}/feed`, HANGAR_GOLAND_GEO: `${base}/geo` },
	})
	await until('the service to listen', () => existsSync(at))
	const a = new Client(at)
	const status = () => a.call('goland.status')
	const initialize = async (n: number, id: number) => {
		a.sendLsp(n, { jsonrpc: '2.0', id, method: 'initialize', params: { capabilities: {} } })
		await until(`answer ${id}`, () => a.lsp.some((m) => m.server === n && m.msg.id === id))
		return a.lsp.find((m) => m.server === n && m.msg.id === id)!.msg.result
	}
	try {
		await a.call('hello')
		await a.call('trust.grant')
		publish('1.0.0', '1', 'Terms one')

		// Chosen, it is looked up; JetBrains saying it may not be used
		// where the environment is, nothing is fetched.
		await a.call('settings.set', { settings: { goServer: 'goland' } })
		const refused = await eventually('the look to be refused', async () => {
			const s = await status()
			return s.state === 'unavailable' ? s : undefined
		})
		assert.equal(refused.message, 'Not here')
		assert.match((await a.call('lsp.start', { language: 'go' })).missing, /unavailable here: Not here/)
		assert.equal(existsSync(join(builds, '1')), false)

		// Fetched where it may be used: the person is to accept its terms.
		geo = 200
		await a.call('goland.check')
		const offered = await eventually('its terms', async () => {
			const s = await status()
			return s.state === 'terms' ? s : undefined
		})
		const hash = createHash('sha256').update('Terms one').digest('hex').slice(0, 16)
		assert.deepEqual([offered.terms, offered.hash, offered.version, offered.server], ['Terms one', hash, '1.0.0', '1'])
		const waiting = await a.call('lsp.start', { language: 'go' })
		assert.match(waiting.missing, /accept JetBrains' terms/)
		assert.equal(waiting.goland.state, 'terms')

		// Accepted, it starts as its extension starts it for a folder:
		// through its router.
		const goland = { eula: hash, region: 'europe', dataSharing: 'anonymous', jvmArgs: ['-Xmx3g'] }
		await a.call('settings.set', { settings: { goServer: 'goland', goland } })
		assert.equal((await status()).state, 'ready')
		const first = await a.call('lsp.start', { language: 'go' })
		assert.equal(typeof first.server, 'number')
		const one = await initialize(first.server, 1)
		assert.equal(one.serverInfo.version, '1')
		assert.deepEqual(one.started, {
			args: ['--eula', hash],
			routed: join(builds, '1', 'bin', 'intellij-server'),
			region: 'europe',
			sharing: 'anonymous',
			jvm: '-Xmx3g',
			init: { workspaceId: `${first.root}#goland-server` },
		})

		// A newer build is put in place, and the server on the older one
		// started again on it; the build before is kept.
		publish('1.0.1', '2', 'Terms one')
		await a.call('goland.check')
		await eventually('the newer build', async () => ((await status()).server === '2' ? true : undefined))
		await until('the server on the older build to stop', () =>
			a.events.some((e) => e.event === 'lsp.exited' && e.params.server === first.server && e.params.why === 'Go by GoLand was updated'),
		)
		const second = await a.call('lsp.start', { language: 'go' })
		assert.equal((await initialize(second.server, 2)).serverInfo.version, '2')
		assert.equal(existsSync(join(builds, '1')), true)

		// A build with other terms waits for them to be accepted; the
		// build two before is removed.
		publish('1.0.2', '3', 'Terms two')
		await a.call('goland.check')
		const again = await eventually('the newer terms', async () => {
			const s = await status()
			return s.server === '3' ? s : undefined
		})
		assert.equal(again.state, 'terms')
		assert.equal(again.terms, 'Terms two')
		assert.equal(existsSync(join(builds, '1')), false)
		assert.equal(existsSync(join(builds, '2')), true)
	} finally {
		a.close()
		svc.kill()
		http.close()
	}
})
