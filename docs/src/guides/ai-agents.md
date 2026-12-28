# AI agents (MCP)

`loadr mcp` lets AI agents such as Claude Code write load tests that work: they can look
things up in loadr's docs, check a test, run it and read the results. It is a server for the
[Model Context Protocol](https://modelcontextprotocol.io/), which most agents speak.

## Set up

Claude Code:

```bash
claude mcp add loadr -- loadr mcp
```

Any other agent with a settings file for MCP servers:

```json
{
  "mcpServers": {
    "loadr": { "command": "loadr", "args": ["mcp"] }
  }
}
```

Then ask, for example: *"Write a loadr test for the checkout API in `openapi.yaml`, with 95%
of requests below 300 ms. Try it against localhost:3000."*

## Tools

| Tool | What it does | Changes anything? |
|---|---|---|
| `validate_test` | Checks a YAML or script test and says what is wrong, and where | no, but runs the script's code outside of functions, and loads its imports |
| `run_test` | Runs it (`vus`, `duration`, `iterations` and `env` are optional) and returns the exit code and the summary | **sends real traffic** |
| `search_docs` | Finds pages in these docs | no |
| `read_docs` | Returns a page, or the types of the script modules | no |

The docs are part of the program: they fit the installed version and need no internet.

## Safety

- The agent starts load tests on your behalf. Keep your agent's question before `run_test`
  switched on, unless it only reaches test systems.
- Only tests below the directory that it was started in can be checked and run. `--dir DIR`
  sets another one. A test itself can still do all that `loadr run` lets it do, except for
  loading plugins that are not installed and writing results (`outputs`) anywhere but into
  `.json`, `.jsonl`, `.ndjson` and `.csv` files below that directory. So it can read the
  variables of the environment, and a YAML test also files elsewhere, and send them
  somewhere: start `loadr mcp` without variables that matter, and as a user or in a
  container that cannot read what the agent must not see.
- What the agent passes as `env` is for the test alone; it does not change how loadr works.
- `loadr mcp` opens no port: it talks to the program that started it, and to no one else.
- When the agent cancels a run or goes away, the run stops.
- Do not give an agent passwords for `env`: it sees what it passes on. Put them in the
  environment that it is started in, or into [secrets](../yaml/variables.md).

[`loadr scenario`](../getting-started/cli.md) is the other way round: loadr asks a model to
write one YAML test.
