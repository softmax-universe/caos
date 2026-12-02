# Compiled Go workers

`std/go-build` accepts `src`, a single Go file importing the standard library
and/or the `std/go` prelude (`caos/w`, `github.com/bitfield/script`). It returns
`curry(std/runner, worker1=<CGO_ENABLED=0 binary>)`, not a build report.

Use an entry with a dependency `../go-build go-build`:

```
W=run --base:@=DEEP-DEPS/go-build --src:@=worker.go
curry --base=$W --help=$HELP
```

Compilation is a content-addressed job. Source or prelude/toolchain changes
recompile; changing runtime arguments does not. `output-runner` optionally
selects a runtime with additional programs (the default runner has no git,
Go toolchain, or CA bundle). Existing `std/go` script entries remain supported.
