# multica-fleet plan

Plan for replacing this repository with **multica-fleet**: per-user Multica machines on Kubernetes. Each
Multica machine is one permanently running pod (stock `multica daemon`, CLIs, Docker and Nix in a Kata VM)
that its owner manages in a web portal. One repository with the Rust controller, portal and in-pod agent,
the Helm chart and the machine image.

- Source: `main.typ` (text), `diagrams.typ` (fletcher flowcharts, chronos sequence diagrams)
- Output: `multica-fleet-plan.pdf`
- Build: `./build.sh` (runs `typst` from nixpkgs via `nix shell`; the Typst packages are downloaded on first use)
