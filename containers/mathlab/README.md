# Math Lab container

A container image for running Spark mathematical research flows: Lean 4 with a
prebuilt, pinned Mathlib as the proof gatekeeper, plus the experimental-math
stack (CaDiCaL, kissat, drat-trim, Z3, cvc5, nauty, PARI/GP, CBC, CSDP, and a
Python venv with sympy/networkx/python-sat/z3-solver/cypari2/highspy), the
codex CLI, and `spark-server`.

## Build

    containers/mathlab/build.sh

Builds `spark-mathlab:latest` (~13 GB; the Mathlib cache pull dominates) from
the repo root context. `spark-server` compiles inside Docker for the image
architecture, so the same build works on Linux and macOS (Docker Desktop)
hosts, including Apple Silicon.

## Run `spark-server` inside the container

Run the container as its own Spark environment (standalone, or linked to a host
Spark environment via `spark environment pair-code` and
`spark environment link add`). Mount persistent directories for Spark's home
and your math projects so state, runs, and Codex sign-in survive container
restarts:

```sh
docker run -d --name spark-mathlab \
  -p 127.0.0.1:4243:4242 \
  -v /home/YOU/.spark-mathlab:/spark-home \
  -v /home/YOU/math-projects:/workspace \
  -e SPARK_HOME=/spark-home \
  spark-mathlab:latest \
  spark-server serve --host 0.0.0.0 --port 4242
```

Sign in once through Spark's Settings screen or run these commands on the host
after the container starts. Codex stores credentials under the mounted `SPARK_HOME`.
Keep the host's `auth.json` separate.

```sh
docker exec spark-mathlab mkdir -p /spark-home/runtime/codex/.codex
docker exec -it spark-mathlab \
  env CODEX_HOME=/spark-home/runtime/codex/.codex codex login --device-auth
```

## Use

Open the container's Spark server directly (for example `http://127.0.0.1:4243`)
or pair it as a linked environment from your primary Spark server so flows and
conversations can delegate math work to it.

The bundled flows under `flows/math-research/` seed empty project directories
from `/opt/mathlab/workspace-template` (integrity rules in its `AGENTS.md`;
problem and current-state memory templates) and `/opt/mathlab/template` (a Lean
project wired to the image's prebuilt Mathlib; pinned commit recorded in
`/opt/mathlab/MATHLIB_COMMIT`).

Programs on the same problem should reuse one project directory. The research
program keeps the exact question in `problem.md`, the concise current claim
state in `state.md`, immutable action records under `history/`, and supporting
artifacts under `evidence/`.
