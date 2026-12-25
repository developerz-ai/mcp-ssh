# developerz-ai/mcp-ssh — docs

> Index — established by the developerz.ai maintainer agent for the maintainers of this repository. Add a line when you add a page.

| Where | What lives there |
|---|---|
| [`idea/`](idea/) | Why this repository is shaped the way it is: the product idea, the architecture, the principles a change is weighed against. *(not created yet)* |
| [`standards/`](standards/) | How work is done here: the rules a change follows, and for each rule the check that enforces it. *(not created yet)* |
| [`plans/`](plans/) | Execution plans by date, each with a `status.yml` tracker. |
| [`module-map.md`](module-map.md), [`execution-model.md`](execution-model.md) | What each source file owns; how jobs run, page, persist and die. |
| [`changelog/`](changelog/) | One file per release, plus `unreleased.md`; indexed by [`CHANGELOG.md`](../CHANGELOG.md). |
| [`usage.md`](usage.md), [`architecture.md`](architecture.md), [`deploy.md`](deploy.md), [`connect-claude.md`](connect-claude.md), [`prompts/`](prompts/) | The user docs (indexed in the root README). |

The brain itself is the repo root's [`CLAUDE.md`](../CLAUDE.md); the
commands are `bin/{setup,dev,check,stop}`.
