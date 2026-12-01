// Go by GoLand's server for the tests: answers initialize with how it was
// started (its arguments, the launcher the router was given, the
// environment its launcher reads, the initializationOptions, and which
// build it is), and shutdown.
let buf = Buffer.alloc(0)
const send = (m) => {
	const body = Buffer.from(JSON.stringify({ jsonrpc: '2.0', ...m }))
	process.stdout.write(`Content-Length: ${body.length}\r\n\r\n`)
	process.stdout.write(body)
}
process.stdin.on('data', (c) => {
	buf = Buffer.concat([buf, c])
	for (;;) {
		const end = buf.indexOf('\r\n\r\n')
		if (end < 0) return
		const len = Number(/Content-Length: (\d+)/.exec(buf.subarray(0, end).toString())[1])
		if (buf.length < end + 4 + len) return
		const m = JSON.parse(buf.subarray(end + 4, end + 4 + len).toString())
		buf = buf.subarray(end + 4 + len)
		if (m.method === 'initialize') {
			send({
				id: m.id,
				result: {
					capabilities: { textDocumentSync: 1 },
					serverInfo: { name: 'goland', version: process.env.FAKE_BUILD },
					started: {
						args: process.argv.slice(2),
						routed: process.env.FAKE_ROUTED ?? null,
						region: process.env.INTELLIJ_REGION ?? null,
						sharing: process.env.INTELLIJ_DATA_SHARING ?? null,
						jvm: process.env.IJ_JAVA_OPTIONS ?? null,
						init: m.params?.initializationOptions ?? null,
					},
				},
			})
		} else if (m.method === 'shutdown') send({ id: m.id, result: null })
		else if (m.method === 'exit') process.exit(0)
	}
})
