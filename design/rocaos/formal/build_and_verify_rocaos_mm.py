#!/usr/bin/env python3
"""Build and dual-verify `rocaos_invariants.mm` and `rocaos_theorem_cards.json`.

Generates a self-contained, zero-placeholder (`0` `?` steps), 7-bit printable-ASCII
Metamath database proving the core algebraic invariants of RoCAOS from textbook
Lukasiewicz propositional logic, equational logic, and commutative-ring / module
axioms, then verifies every theorem through:
  1. An independent strict Python RPN Metamath proof & M1 `TheoremCard` verifier;
  2. `/usr/local/bin/forematics`, when installed (full-database and per-theorem timings);
  3. Exhaustive / stratified finite-model verification over F_83, F_83[i] (84-angle
     unit circle), F_65521, and F_65537 (`OMP_NUM_THREADS=2`, `< 10s`).
"""

from __future__ import annotations

import dataclasses
import hashlib
import json
import os
from pathlib import Path
import random
import re
import subprocess
import time


# ---------------------------------------------------------------------------
# 1. Typed Metamath AST + Zero-Placeholder RPN Proof Builder
# ---------------------------------------------------------------------------


@dataclasses.dataclass(frozen=True)
class Expr:
    """Typed Metamath expression carrying sort, token tuple, and RPN build sequence."""

    tc: str
    tokens: tuple[str, ...]
    rpn: tuple[str, ...]


@dataclasses.dataclass(frozen=True)
class Proof:
    """Verified proof object tracking `|- concl` and its exact RPN label sequence."""

    concl: Expr
    rpn: tuple[str, ...]


@dataclasses.dataclass(frozen=True)
class RuleSig:
    label: str
    mand_f: tuple[tuple[str, str], ...]
    e_hyps: tuple[tuple[str, ...], ...]
    concl: tuple[str, ...]


class MMBuilder:
    """Constructs a formatted 7-bit ASCII Metamath `.mm` file with checked RPN steps."""

    def __init__(self) -> None:
        self.lines: list[str] = []
        self.consts: set[str] = set()
        self.vars: set[str] = set()
        self.seen_labels: set[str] = set()
        self.f_order: list[tuple[str, str, str]] = []
        self.var_expr: dict[str, Expr] = {}
        self.rules: dict[str, RuleSig] = {}
        self._syn_pats: dict[str, tuple[str, tuple[str, ...], tuple[tuple[str, str], ...]]] = {}

    def comment(self, text: str) -> None:
        for line in text.strip("\n").splitlines():
            assert "$(" not in line and "$)" not in line
            self.lines.append(f"$( {line:<72s} $)")

    def blank(self) -> None:
        self.lines.append("")

    def _register_label(self, label: str) -> None:
        assert label not in (self.consts | self.vars | self.seen_labels), f"Collision on {label}"
        self.seen_labels.add(label)

    def add_c(self, *syms: str) -> None:
        for s in syms:
            assert s not in (self.consts | self.vars | self.seen_labels), f"Duplicate $c {s}"
            self.consts.add(s)
        self.lines.append("$c " + " ".join(syms) + " $.")

    def add_v(self, *syms: str) -> None:
        for s in syms:
            assert s not in (self.consts | self.vars | self.seen_labels), f"Duplicate $v {s}"
            self.vars.add(s)
        self.lines.append("$v " + " ".join(syms) + " $.")

    def add_f(self, label: str, tc: str, var: str) -> Expr:
        self._register_label(label)
        assert tc in self.consts and var in self.vars
        self.f_order.append((label, tc, var))
        ex = Expr(tc, (var,), (label,))
        self.var_expr[var] = ex
        self.lines.append(f"{label:<10s} $f {tc} {var} $.")
        return ex

    def _mand_f_for(self, token_seqs: list[tuple[str, ...]]) -> tuple[tuple[str, str], ...]:
        used = {tok for seq in token_seqs for tok in seq[1:] if tok in self.vars}
        ordered = tuple((tc, v) for _, tc, v in self.f_order if v in used)
        assert {v for _, v in ordered} == used, f"Missing $f for {used - {v for _, v in ordered}}"
        return ordered

    def add_syntax(self, label: str, tc: str, pattern: str) -> None:
        self._register_label(label)
        pat_toks = tuple(pattern.split())
        toks = (tc,) + pat_toks
        mand_f = self._mand_f_for([toks])
        self.rules[label] = RuleSig(label, mand_f, (), toks)
        self._syn_pats[label] = (tc, pat_toks, mand_f)
        self.lines.append(f"{label:<16s} $a {tc} {pattern} $.")

    def syn(self, label: str, **bindings: Expr) -> Expr:
        tc, pat, mand_f = self._syn_pats[label]
        rpn: list[str] = []
        tok_map: dict[str, tuple[str, ...]] = {}
        for req_tc, v in mand_f:
            arg = bindings[v]
            assert arg.tc == req_tc, f"{label} expected {v}:{req_tc}, got {arg.tc}"
            rpn.extend(arg.rpn)
            tok_map[v] = arg.tokens
        rpn.append(label)
        out_toks = tuple(x for t in pat for x in tok_map.get(t, (t,)))
        return Expr(tc, out_toks, tuple(rpn))

    def add_axiom(
        self,
        label: str,
        concl_wff: Expr,
        *,
        e_hyps: list[tuple[str, Expr]] | None = None,
    ) -> None:
        self._register_label(label)
        assert concl_wff.tc == "wff"
        e_list = e_hyps or []
        for elbl, eex in e_list:
            self._register_label(elbl)
            assert eex.tc == "wff"
        e_toks = tuple(("|-",) + eex.tokens for _, eex in e_list)
        stmt_toks = ("|-",) + concl_wff.tokens
        mand_f = self._mand_f_for(list(e_toks) + [stmt_toks])
        self.rules[label] = RuleSig(label, mand_f, e_toks, stmt_toks)
        stmt_str = "|- " + " ".join(concl_wff.tokens)
        if not e_list:
            self.lines.append(f"{label:<24s} $a {stmt_str} $.")
        else:
            self.lines.append("${")
            for elbl, eex in e_list:
                self.lines.append(f"  {elbl:<22s} $e |- {' '.join(eex.tokens)} $.")
            self.lines.append(f"  {label:<22s} $a {stmt_str} $.")
            self.lines.append("$}")

    def apply(
        self,
        label: str,
        bindings: dict[str, Expr],
        e_proofs: list[Proof] | None = None,
    ) -> Proof:
        sig = self.rules[label]
        eps = e_proofs or []
        assert len(eps) == len(sig.e_hyps), f"{label}: expected {len(sig.e_hyps)} $e, got {len(eps)}"
        rpn: list[str] = []
        subst_toks: dict[str, tuple[str, ...]] = {}
        for req_tc, v in sig.mand_f:
            assert v in bindings, f"{label}: missing binding for mandatory var {v!r}"
            arg = bindings[v]
            assert arg.tc == req_tc, f"{label}: var {v} expects {req_tc}, got {arg.tc}"
            rpn.extend(arg.rpn)
            subst_toks[v] = arg.tokens
        for ep, exp_e in zip(eps, sig.e_hyps):
            want = (exp_e[0],) + tuple(x for t in exp_e[1:] for x in subst_toks.get(t, (t,)))
            got = ("|-",) + ep.concl.tokens
            assert got == want, f"{label} $e mismatch:\n  got:  {' '.join(got)}\n  want: {' '.join(want)}"
            rpn.extend(ep.rpn)
        rpn.append(label)
        assert sig.concl[0] == "|-"
        out_wff_toks = tuple(x for t in sig.concl[1:] for x in subst_toks.get(t, (t,)))
        # Note: Proof.concl only needs tokens & tc='wff' unless used itself as a wff binding;
        # we construct wff RPN lazily only when a formula is substituted into a propositional rule.
        return Proof(Expr("wff", out_wff_toks, ()), tuple(rpn))

    def hyp(self, label: str, wff_expr: Expr) -> Proof:
        assert wff_expr.tc == "wff"
        return Proof(wff_expr, (label,))

    def add_theorem(
        self,
        label: str,
        concl_wff: Expr,
        proof: Proof,
        *,
        doc: str,
        e_hyps: list[tuple[str, Expr]] | None = None,
    ) -> None:
        self._register_label(label)
        assert concl_wff.tc == "wff"
        assert proof.concl.tokens == concl_wff.tokens, (
            f"QED mismatch in {label}:\n"
            f"  proved: {' '.join(proof.concl.tokens)}\n"
            f"  goal:   {' '.join(concl_wff.tokens)}"
        )
        assert "?" not in proof.rpn, f"Placeholder '?' forbidden in {label}"
        e_list = e_hyps or []
        for elbl, eex in e_list:
            self._register_label(elbl)
            assert eex.tc == "wff"
        e_toks = tuple(("|-",) + eex.tokens for _, eex in e_list)
        stmt_toks = ("|-",) + concl_wff.tokens
        mand_f = self._mand_f_for(list(e_toks) + [stmt_toks])
        self.rules[label] = RuleSig(label, mand_f, e_toks, stmt_toks)

        self.comment(doc)
        stmt_str = "|- " + " ".join(concl_wff.tokens)
        rpn_lines: list[str] = []
        cur: list[str] = []
        for tok in proof.rpn:
            if sum(len(x) + 1 for x in cur) + len(tok) > 70 and cur:
                rpn_lines.append(" ".join(cur))
                cur = [tok]
            else:
                cur.append(tok)
        if cur:
            rpn_lines.append(" ".join(cur))
        rpn_lines[-1] = rpn_lines[-1] + " $."

        if not e_list:
            self.lines.append(f"{label} $p {stmt_str} $=")
            for rl in rpn_lines:
                self.lines.append("  " + rl)
        else:
            self.lines.append("${")
            for elbl, eex in e_list:
                self.lines.append(f"  {elbl:<22s} $e |- {' '.join(eex.tokens)} $.")
            self.lines.append(f"  {label} $p {stmt_str} $=")
            for rl in rpn_lines:
                self.lines.append("    " + rl)
            self.lines.append("$}")
        self.blank()


# ---------------------------------------------------------------------------
# 2. Certified Commutative-Ring Polynomial Normalizer (Zero Custom Axioms)
# ---------------------------------------------------------------------------


@dataclasses.dataclass(frozen=True)
class SignedMonom:
    sign: int  # +1 or -1
    vars: tuple[str, ...]  # sorted variable names; () denotes 1
    monom_expr: Expr  # right-associated product Expr (`1` if vars == ())
    term_expr: Expr  # `monom_expr` if sign == +1 else `( - monom_expr )`


@dataclasses.dataclass(frozen=True)
class CanonPoly:
    terms: tuple[SignedMonom, ...]  # sorted by vars; no var-tuple appears with both +1 and -1
    expr: Expr  # `0` if empty, else right-associated sum `t1 + (t2 + ... + tr)`


class RingProofToolkit:
    """Equational combinators & certified Z[vars] polynomial normalizer in Metamath."""

    def __init__(self, b: MMBuilder) -> None:
        self.b = b
        self.c0 = b.syn("syn-0")
        self.c1 = b.syn("syn-1")
        self.c2 = b.syn("syn-2")
        # Map every ring expression's token tuple to its typed `Expr` (with RPN)
        # so equational proofs can inspect LHS/RHS terms directly.
        self._expr_index: dict[tuple[str, ...], Expr] = {}
        self._atom_exprs: dict[str, Expr] = {}
        self.reg(self.c0)
        self.reg(self.c1)
        self.reg(self.c2)
        for ex in b.var_expr.values():
            if ex.tc in ("ring", "pair", "solid"):
                self.reg(ex)

    def reg(self, ex: Expr) -> Expr:
        self._expr_index[ex.tokens] = ex
        return ex

    def add(self, x: Expr, y: Expr) -> Expr:
        return self.reg(self.b.syn("syn-add", a=x, b=y))

    def sub(self, x: Expr, y: Expr) -> Expr:
        return self.reg(self.b.syn("syn-sub", a=x, b=y))

    def neg(self, x: Expr) -> Expr:
        return self.reg(self.b.syn("syn-neg", a=x))

    def mul(self, x: Expr, y: Expr) -> Expr:
        return self.reg(self.b.syn("syn-mul", a=x, b=y))

    def sq(self, x: Expr) -> Expr:
        return self.reg(self.b.syn("syn-sq", a=x))

    def eq(self, x: Expr, y: Expr) -> Expr:
        self.reg(x)
        self.reg(y)
        return self.b.syn("syn-weq", a=x, b=y)

    def resolve_solid_expr(self, toks: tuple[str, ...]) -> Expr:
        if len(toks) == 1:
            if toks[0] == "0s":
                return self.b.syn("syn-s0")
            return self.b.var_expr[toks[0]]
        if toks[0] == "(" and toks[1] == "negS" and toks[-1] == ")":
            return self.b.syn("syn-sneg", s1=self.resolve_solid_expr(toks[2:-1]))
        assert toks[0] == "(" and toks[-1] == ")", f"Bad solid expr: {' '.join(toks)}"
        depth = 0
        for idx in range(1, len(toks) - 1):
            tk = toks[idx]
            if tk == "(":
                depth += 1
            elif tk == ")":
                depth -= 1
            elif depth == 0 and tk in ("+s", "-s"):
                lhs = self.resolve_solid_expr(toks[1:idx])
                rhs = self.resolve_solid_expr(toks[idx + 1 : -1])
                return self.b.syn("syn-sadd" if tk == "+s" else "syn-ssub", s1=lhs, s2=rhs)
        raise AssertionError(f"Could not parse solid expr: {' '.join(toks)}")

    def resolve_pair_expr(self, toks: tuple[str, ...]) -> Expr:
        if len(toks) == 1:
            return self.b.var_expr[toks[0]]
        if toks[0] == "<" and toks[-1] == ">":
            depth = 0
            for idx in range(1, len(toks) - 1):
                tk = toks[idx]
                if tk in ("(", "<"):
                    depth += 1
                elif tk in (")", ">"):
                    depth -= 1
                elif depth == 0 and tk == ",":
                    return self.b.syn(
                        "syn-pair",
                        a=self.resolve_ring_expr(toks[1:idx]),
                        b=self.resolve_ring_expr(toks[idx + 1 : -1]),
                    )
        assert toks[0] == "(" and toks[-1] == ")", f"Bad pair expr: {' '.join(toks)}"
        depth = 0
        for idx in range(1, len(toks) - 1):
            tk = toks[idx]
            if tk in ("(", "<"):
                depth += 1
            elif tk in (")", ">"):
                depth -= 1
            elif depth == 0 and tk in ("+p", "-p"):
                return self.b.syn(
                    "syn-padd" if tk == "+p" else "syn-psub",
                    p1=self.resolve_pair_expr(toks[1:idx]),
                    p2=self.resolve_pair_expr(toks[idx + 1 : -1]),
                )
        raise AssertionError(f"Could not parse pair expr: {' '.join(toks)}")

    def resolve_ring_expr(self, toks: tuple[str, ...]) -> Expr:
        if toks in self._expr_index:
            return self._expr_index[toks]
        if len(toks) == 1:
            t = toks[0]
            if t in self.b.var_expr:
                return self.reg(self.b.var_expr[t])
            return self.reg(self.b.syn(f"syn-{t}"))
        if toks[0] == "pi" and toks[1] == "(" and toks[-1] == ")":
            return self.reg(self.b.syn("syn-pi", s1=self.resolve_solid_expr(toks[2:-1])))
        if toks[0] == "pfst" and toks[1] == "(" and toks[-1] == ")":
            return self.reg(self.b.syn("syn-pfst", p1=self.resolve_pair_expr(toks[2:-1])))
        if toks[0] == "sq" and toks[1] == "(" and toks[-1] == ")":
            return self.sq(self.resolve_ring_expr(toks[2:-1]))
        if toks[0] in ("app", "prefixTag", "rotU", "rotV") and toks[1] == "(" and toks[-1] == ")":
            args: list[tuple[str, ...]] = []
            cur_start = 2
            d_c = 0
            for idx in range(2, len(toks) - 1):
                tk = toks[idx]
                if tk in ("(", "<"):
                    d_c += 1
                elif tk in (")", ">"):
                    d_c -= 1
                elif d_c == 0 and tk == ",":
                    args.append(toks[cur_start:idx])
                    cur_start = idx + 1
            args.append(toks[cur_start : len(toks) - 1])
            if toks[0] == "app":
                return self.reg(
                    self.b.syn(
                        "syn-app",
                        f=self.b.var_expr[args[0][0]],
                        a=self.resolve_ring_expr(args[1]),
                    )
                )
            if toks[0] == "prefixTag":
                return self.reg(
                    self.b.syn(
                        "syn-prefixTag",
                        f=self.b.var_expr[args[0][0]],
                        u=self.resolve_ring_expr(args[1]),
                        v=self.resolve_ring_expr(args[2]),
                    )
                )
            if toks[0] == "rotU":
                return self.reg(
                    self.b.syn(
                        "syn-rotU",
                        inv2=self.resolve_ring_expr(args[0]),
                        c=self.resolve_ring_expr(args[1]),
                        th=self.resolve_ring_expr(args[2]),
                    )
                )
            return self.reg(
                self.b.syn(
                    "syn-rotV",
                    inv2=self.resolve_ring_expr(args[0]),
                    c=self.resolve_ring_expr(args[1]),
                    th=self.resolve_ring_expr(args[2]),
                )
            )
        if toks[0] == "(" and toks[1] == "-" and toks[-1] == ")":
            return self.neg(self.resolve_ring_expr(toks[2:-1]))
        assert toks[0] == "(" and toks[-1] == ")", f"Unregistered non-paren ring expr: {' '.join(toks)}"
        depth = 0
        for idx in range(1, len(toks) - 1):
            tk = toks[idx]
            if tk in ("(", "<"):
                depth += 1
            elif tk in (")", ">"):
                depth -= 1
            elif depth == 0 and tk in ("+", "-", "*"):
                lhs = self.resolve_ring_expr(toks[1:idx])
                rhs = self.resolve_ring_expr(toks[idx + 1 : -1])
                if tk == "+":
                    return self.add(lhs, rhs)
                if tk == "-":
                    return self.sub(lhs, rhs)
                return self.mul(lhs, rhs)
        raise AssertionError(f"Could not parse ring expr: {' '.join(toks)}")

    def split_eq(self, p: Proof) -> tuple[Expr, Expr]:
        toks = p.concl.tokens
        assert toks[0] == "(" and toks[-1] == ")"
        depth = 0
        eq_idx = -1
        for idx in range(1, len(toks) - 1):
            t = toks[idx]
            if t in ("(", "<"):
                depth += 1
            elif t in (")", ">"):
                depth -= 1
            elif depth == 0 and t == "=":
                eq_idx = idx
                break
        assert eq_idx != -1, f"Not a ring equality: {' '.join(toks)}"
        lhs_toks = toks[1:eq_idx]
        rhs_toks = toks[eq_idx + 1 : -1]
        return self.resolve_ring_expr(lhs_toks), self.resolve_ring_expr(rhs_toks)

    def refl(self, x: Expr) -> Proof:
        self.reg(x)
        return self.b.apply("ax-eq-refl", {"a": x})

    def sym(self, p: Proof) -> Proof:
        lhs, rhs = self.split_eq(p)
        return self.b.apply("lem-eq-sym", {"a": lhs, "b": rhs}, [p])

    def trans(self, p1: Proof, p2: Proof) -> Proof:
        a, b1 = self.split_eq(p1)
        b2, c = self.split_eq(p2)
        assert b1.tokens == b2.tokens, (
            f"Transitivity mismatch:\n  p1 rhs: {' '.join(b1.tokens)}\n  p2 lhs: {' '.join(b2.tokens)}"
        )
        return self.b.apply("lem-eq-trans", {"a": a, "b": b1, "c": c}, [p1, p2])

    def chain(self, *steps: Proof) -> Proof:
        assert steps
        cur = steps[0]
        for nxt in steps[1:]:
            cur = self.trans(cur, nxt)
        return cur

    def cong_add(self, p1: Proof, p2: Proof) -> Proof:
        a, b = self.split_eq(p1)
        c, d = self.split_eq(p2)
        self.add(a, c)
        self.add(b, d)
        return self.b.apply("ax-add-cong", {"a": a, "b": b, "c": c, "d": d}, [p1, p2])

    def cong_add_l(self, p: Proof, c: Expr) -> Proof:
        return self.cong_add(p, self.refl(c))

    def cong_add_r(self, c: Expr, p: Proof) -> Proof:
        return self.cong_add(self.refl(c), p)

    def cong_mul(self, p1: Proof, p2: Proof) -> Proof:
        a, b = self.split_eq(p1)
        c, d = self.split_eq(p2)
        self.mul(a, c)
        self.mul(b, d)
        return self.b.apply("ax-mul-cong", {"a": a, "b": b, "c": c, "d": d}, [p1, p2])

    def cong_mul_l(self, p: Proof, c: Expr) -> Proof:
        return self.cong_mul(p, self.refl(c))

    def cong_mul_r(self, c: Expr, p: Proof) -> Proof:
        return self.cong_mul(self.refl(c), p)

    def cong_neg(self, p: Proof) -> Proof:
        a, b = self.split_eq(p)
        self.neg(a)
        self.neg(b)
        return self.b.apply("ax-neg-cong", {"a": a, "b": b}, [p])

    def cong_sub(self, p1: Proof, p2: Proof) -> Proof:
        a, b = self.split_eq(p1)
        c, d = self.split_eq(p2)
        self.sub(a, c)
        self.sub(b, d)
        return self.b.apply("lem-sub-cong", {"a": a, "b": b, "c": c, "d": d}, [p1, p2])

    def cong_sq(self, p: Proof) -> Proof:
        a, b = self.split_eq(p)
        self.sq(a)
        self.sq(b)
        return self.b.apply("lem-sq-cong", {"a": a, "b": b}, [p])

    # --- Monomial & Polynomial Normalization Proof Compiler ---

    def _make_signed(self, sign: int, vars_tup: tuple[str, ...], m_expr: Expr) -> SignedMonom:
        self.reg(m_expr)
        t_expr = m_expr if sign == 1 else self.neg(m_expr)
        return SignedMonom(sign, vars_tup, m_expr, t_expr)

    def _insert_var_monom(
        self, v_name: str, v_expr: Expr, vars_tup: tuple[str, ...], m_expr: Expr
    ) -> tuple[tuple[str, ...], Expr, Proof]:
        """Given `v_expr` and canonical monomial `m_expr` (non-empty `vars_tup`),
        returns `(new_vars, new_m_expr, Proof(v_expr * m_expr = new_m_expr))`.
        """
        assert vars_tup
        if len(vars_tup) == 1:
            u_name = vars_tup[0]
            if v_name <= u_name:
                out_ex = self.mul(v_expr, m_expr)
                return (v_name, u_name), out_ex, self.refl(out_ex)
            out_ex = self.mul(m_expr, v_expr)
            return (u_name, v_name), out_ex, self.b.apply("ax-mul-comm", {"a": v_expr, "b": m_expr})

        u_name = vars_tup[0]
        u_expr = self._atom_exprs[u_name]
        # m_expr is `( u_expr * rest_expr )`
        rest_vars = vars_tup[1:]
        rest_expr = self._build_monom_expr(rest_vars)
        if v_name <= u_name:
            out_ex = self.mul(v_expr, m_expr)
            return (v_name,) + vars_tup, out_ex, self.refl(out_ex)

        # v_name > u_name: `v * (u * rest) = u * (v * rest) = u * inserted`
        step_swap = self.b.apply("lem-mul-left-comm", {"a": v_expr, "b": u_expr, "c": rest_expr})
        sub_vars, sub_ex, sub_pf = self._insert_var_monom(v_name, v_expr, rest_vars, rest_expr)
        out_ex = self.mul(u_expr, sub_ex)
        return (u_name,) + sub_vars, out_ex, self.trans(step_swap, self.cong_mul_r(u_expr, sub_pf))

    def _build_monom_expr(self, vars_tup: tuple[str, ...]) -> Expr:
        if not vars_tup:
            return self.c1
        cur = self._atom_exprs[vars_tup[-1]]
        for v_name in reversed(vars_tup[:-1]):
            cur = self.mul(self._atom_exprs[v_name], cur)
        return cur

    def _mul_monoms(
        self, v1: tuple[str, ...], e1: Expr, v2: tuple[str, ...], e2: Expr
    ) -> tuple[tuple[str, ...], Expr, Proof]:
        if not v1:
            return v2, e2, self.b.apply("lem-one-mul", {"a": e2})
        if not v2:
            return v1, e1, self.b.apply("ax-mul-one", {"a": e1})
        if len(v1) == 1:
            return self._insert_var_monom(v1[0], e1, v2, e2)
        head_name = v1[0]
        head_ex = self._atom_exprs[head_name]
        tail_vars = v1[1:]
        tail_ex = self._build_monom_expr(tail_vars)
        # (head * tail) * e2 = head * (tail * e2)
        p_assoc = self.b.apply("ax-mul-assoc", {"a": head_ex, "b": tail_ex, "c": e2})
        mid_vars, mid_ex, p_mid = self._mul_monoms(tail_vars, tail_ex, v2, e2)
        p_step2 = self.cong_mul_r(head_ex, p_mid)
        out_vars, out_ex, p_ins = self._insert_var_monom(head_name, head_ex, mid_vars, mid_ex)
        return out_vars, out_ex, self.chain(p_assoc, p_step2, p_ins)

    def _mul_signed_monoms(self, t1: SignedMonom, t2: SignedMonom) -> tuple[SignedMonom, Proof]:
        mv, mex, mpf = self._mul_monoms(t1.vars, t1.monom_expr, t2.vars, t2.monom_expr)
        if t1.sign == 1 and t2.sign == 1:
            return self._make_signed(1, mv, mex), mpf
        if t1.sign == 1 and t2.sign == -1:
            # m1 * (- m2) = - (m1 * m2) = - mex
            p1 = self.b.apply("lem-mul-neg-r", {"a": t1.monom_expr, "b": t2.monom_expr})
            return self._make_signed(-1, mv, mex), self.trans(p1, self.cong_neg(mpf))
        if t1.sign == -1 and t2.sign == 1:
            # (- m1) * m2 = - (m1 * m2) = - mex
            p1 = self.b.apply("lem-mul-neg-l", {"a": t1.monom_expr, "b": t2.monom_expr})
            return self._make_signed(-1, mv, mex), self.trans(p1, self.cong_neg(mpf))
        # (- m1) * (- m2) = m1 * m2 = mex
        p1 = self.b.apply("lem-neg-mul-neg", {"a": t1.monom_expr, "b": t2.monom_expr})
        return self._make_signed(1, mv, mex), self.trans(p1, mpf)

    def _build_sum_expr(self, terms: tuple[SignedMonom, ...]) -> Expr:
        if not terms:
            return self.c0
        cur = terms[-1].term_expr
        for tm in reversed(terms[:-1]):
            cur = self.add(tm.term_expr, cur)
        return cur

    def _insert_term(self, tm: SignedMonom, poly: CanonPoly) -> tuple[CanonPoly, Proof]:
        """Returns `(new_poly, Proof(tm.term_expr + poly.expr = new_poly.expr))`."""
        if not poly.terms:
            p = self.b.apply("ax-add-zero", {"a": tm.term_expr})
            return CanonPoly((tm,), tm.term_expr), p

        head = poly.terms[0]
        tail_terms = poly.terms[1:]

        # Exact opposite sign on identical monomial -> cancel!
        if tm.vars == head.vars and tm.sign == -head.sign:
            if not tail_terms:
                if tm.sign == 1:
                    p = self.b.apply("ax-add-neg", {"a": tm.monom_expr})
                else:
                    p = self.b.apply("lem-neg-add", {"a": tm.monom_expr})
                return CanonPoly((), self.c0), p
            tail_ex = self._build_sum_expr(tail_terms)
            if tm.sign == 1:
                p = self.b.apply("lem-cancel-head-pn", {"a": tm.monom_expr, "b": tail_ex})
            else:
                p = self.b.apply("lem-cancel-head-np", {"a": tm.monom_expr, "b": tail_ex})
            return CanonPoly(tail_terms, tail_ex), p

        # Equal or smaller monomial (same sign if equal): place `tm` in front!
        if tm.vars <= head.vars:
            out_ex = self.add(tm.term_expr, poly.expr)
            return CanonPoly((tm,) + poly.terms, out_ex), self.refl(out_ex)

        # tm.vars > head.vars: commute `tm` past `head`
        if not tail_terms:
            out_ex = self.add(head.term_expr, tm.term_expr)
            p = self.b.apply("ax-add-comm", {"a": tm.term_expr, "b": head.term_expr})
            return CanonPoly((head, tm), out_ex), p

        tail_ex = self._build_sum_expr(tail_terms)
        tail_poly = CanonPoly(tail_terms, tail_ex)
        p_swap = self.b.apply(
            "lem-add-left-comm", {"a": tm.term_expr, "b": head.term_expr, "c": tail_ex}
        )
        sub_poly, p_sub = self._insert_term(tm, tail_poly)
        p_cong = self.cong_add_r(head.term_expr, p_sub)
        if not sub_poly.terms:
            # head + 0 = head
            p_zero = self.b.apply("ax-add-zero", {"a": head.term_expr})
            return CanonPoly((head,), head.term_expr), self.chain(p_swap, p_cong, p_zero)
        out_ex = self.add(head.term_expr, sub_poly.expr)
        return CanonPoly((head,) + sub_poly.terms, out_ex), self.trans(p_swap, p_cong)

    def _add_polys(self, p1: CanonPoly, p2: CanonPoly) -> tuple[CanonPoly, Proof]:
        if not p1.terms:
            return p2, self.b.apply("lem-zero-add", {"a": p2.expr})
        if not p2.terms:
            return p1, self.b.apply("ax-add-zero", {"a": p1.expr})
        if len(p1.terms) == 1:
            return self._insert_term(p1.terms[0], p2)
        head = p1.terms[0]
        tail_terms = p1.terms[1:]
        tail_ex = self._build_sum_expr(tail_terms)
        tail_poly = CanonPoly(tail_terms, tail_ex)
        p_assoc = self.b.apply(
            "ax-add-assoc", {"a": head.term_expr, "b": tail_ex, "c": p2.expr}
        )
        mid_poly, p_mid = self._add_polys(tail_poly, p2)
        p_step2 = self.cong_add_r(head.term_expr, p_mid)
        out_poly, p_ins = self._insert_term(head, mid_poly)
        return out_poly, self.chain(p_assoc, p_step2, p_ins)

    def _neg_term(self, tm: SignedMonom) -> tuple[SignedMonom, Proof]:
        if tm.sign == 1:
            neg_tm = self._make_signed(-1, tm.vars, tm.monom_expr)
            return neg_tm, self.refl(neg_tm.term_expr)
        pos_tm = self._make_signed(1, tm.vars, tm.monom_expr)
        return pos_tm, self.b.apply("lem-neg-neg", {"a": tm.monom_expr})

    def _neg_poly(self, poly: CanonPoly) -> tuple[CanonPoly, Proof]:
        if not poly.terms:
            return poly, self.b.apply("lem-neg-zero", {})
        if len(poly.terms) == 1:
            ntm, npf = self._neg_term(poly.terms[0])
            return CanonPoly((ntm,), ntm.term_expr), npf
        head = poly.terms[0]
        tail_terms = poly.terms[1:]
        tail_ex = self._build_sum_expr(tail_terms)
        tail_poly = CanonPoly(tail_terms, tail_ex)
        p_dist = self.b.apply("lem-neg-distrib", {"a": head.term_expr, "b": tail_ex})
        nhead, p_nh = self._neg_term(head)
        ntail, p_nt = self._neg_poly(tail_poly)
        p_cong = self.cong_add(p_nh, p_nt)
        out_ex = self.add(nhead.term_expr, ntail.expr)
        return CanonPoly((nhead,) + ntail.terms, out_ex), self.trans(p_dist, p_cong)

    def _mul_term_poly(self, tm: SignedMonom, poly: CanonPoly) -> tuple[CanonPoly, Proof]:
        if not poly.terms:
            return poly, self.b.apply("lem-mul-zero", {"a": tm.term_expr})
        if len(poly.terms) == 1:
            prod_tm, prod_pf = self._mul_signed_monoms(tm, poly.terms[0])
            return CanonPoly((prod_tm,), prod_tm.term_expr), prod_pf
        head = poly.terms[0]
        tail_terms = poly.terms[1:]
        tail_ex = self._build_sum_expr(tail_terms)
        tail_poly = CanonPoly(tail_terms, tail_ex)
        p_dist = self.b.apply(
            "ax-distrib", {"a": tm.term_expr, "b": head.term_expr, "c": tail_ex}
        )
        phead_tm, p_ph = self._mul_signed_monoms(tm, head)
        ptail_poly, p_pt = self._mul_term_poly(tm, tail_poly)
        p_cong = self.cong_add(p_ph, p_pt)
        ins_poly, p_ins = self._insert_term(phead_tm, ptail_poly)
        return ins_poly, self.chain(p_dist, p_cong, p_ins)

    def _mul_polys(self, p1: CanonPoly, p2: CanonPoly) -> tuple[CanonPoly, Proof]:
        if not p1.terms:
            return p1, self.b.apply("lem-zero-mul", {"a": p2.expr})
        if not p2.terms:
            return p2, self.b.apply("lem-mul-zero", {"a": p1.expr})
        if len(p1.terms) == 1:
            return self._mul_term_poly(p1.terms[0], p2)
        head = p1.terms[0]
        tail_terms = p1.terms[1:]
        tail_ex = self._build_sum_expr(tail_terms)
        tail_poly = CanonPoly(tail_terms, tail_ex)
        p_dist = self.b.apply(
            "lem-distrib-r", {"a": head.term_expr, "b": tail_ex, "c": p2.expr}
        )
        left_poly, p_left = self._mul_term_poly(head, p2)
        right_poly, p_right = self._mul_polys(tail_poly, p2)
        p_cong = self.cong_add(p_left, p_right)
        sum_poly, p_sum = self._add_polys(left_poly, right_poly)
        return sum_poly, self.chain(p_dist, p_cong, p_sum)

    def normalize(self, ex: Expr) -> tuple[CanonPoly, Proof]:
        """Normalizes a ring `Expr` to its unique `CanonPoly` with a checked `Proof`."""
        self.reg(ex)
        toks = ex.tokens
        if len(toks) == 1:
            t = toks[0]
            if t == "0":
                return CanonPoly((), self.c0), self.refl(self.c0)
            if t == "1":
                tm = self._make_signed(1, (), self.c1)
                return CanonPoly((tm,), self.c1), self.refl(self.c1)
            if t == "2":
                tm = self._make_signed(1, (), self.c1)
                two_ex = self.add(self.c1, self.c1)
                return CanonPoly((tm, tm), two_ex), self.b.apply("df-2", {})
            atom_key = t
            self._atom_exprs[atom_key] = ex
            tm = self._make_signed(1, (atom_key,), ex)
            return CanonPoly((tm,), ex), self.refl(ex)

        # Opaque function applications on `ring` (`pi ( ... )`, `app ( ... )`, `pfst ( ... )`, etc.)
        if toks[0] in ("pi", "app", "pfst", "prefixTag", "rotU", "rotV"):
            atom_key = " ".join(toks)
            self._atom_exprs[atom_key] = ex
            tm = self._make_signed(1, (atom_key,), ex)
            return CanonPoly((tm,), ex), self.refl(ex)

        # `sq ( inner )`
        if toks[0] == "sq" and toks[1] == "(" and toks[-1] == ")":
            inner = self.resolve_ring_expr(toks[2:-1])
            p_df = self.b.apply("df-sq", {"a": inner})
            ipoly, ipf = self.normalize(inner)
            p_cong = self.cong_mul(ipf, ipf)
            sq_poly, p_mul = self._mul_polys(ipoly, ipoly)
            return sq_poly, self.chain(p_df, p_cong, p_mul)

        # `( - inner )`
        if toks[0] == "(" and toks[1] == "-" and toks[-1] == ")":
            inner = self.resolve_ring_expr(toks[2:-1])
            ipoly, ipf = self.normalize(inner)
            p_cong = self.cong_neg(ipf)
            npoly, p_neg = self._neg_poly(ipoly)
            return npoly, self.trans(p_cong, p_neg)

        # Binary `( lhs op rhs )`
        assert toks[0] == "(" and toks[-1] == ")", f"Cannot parse ring expr {' '.join(toks)}"
        depth = 0
        op_idx = -1
        for idx in range(1, len(toks) - 1):
            tk = toks[idx]
            if tk == "(":
                depth += 1
            elif tk == ")":
                depth -= 1
            elif depth == 0 and tk in ("+", "-", "*"):
                op_idx = idx
                break
        assert op_idx != -1, f"No top-level operator in {' '.join(toks)}"
        op = toks[op_idx]
        lhs = self.resolve_ring_expr(toks[1:op_idx])
        rhs = self.resolve_ring_expr(toks[op_idx + 1 : -1])
        lpoly, lpf = self.normalize(lhs)
        rpoly, rpf = self.normalize(rhs)

        if op == "+":
            p_cong = self.cong_add(lpf, rpf)
            spoly, spf = self._add_polys(lpoly, rpoly)
            return spoly, self.trans(p_cong, spf)
        if op == "-":
            p_df = self.b.apply("df-sub", {"a": lhs, "b": rhs})
            nrpoly, nrpf = self._neg_poly(rpoly)
            p_rneg = self.trans(self.cong_neg(rpf), nrpf)
            p_cong = self.cong_add(lpf, p_rneg)
            spoly, spf = self._add_polys(lpoly, nrpoly)
            return spoly, self.chain(p_df, p_cong, spf)
        # op == "*"
        p_cong = self.cong_mul(lpf, rpf)
        mpoly, mpf = self._mul_polys(lpoly, rpoly)
        return mpoly, self.trans(p_cong, mpf)

    def prove_poly_eq(self, lhs: Expr, rhs: Expr) -> Proof:
        """Proves `|- ( lhs = rhs )` for any universal commutative-ring polynomial identity."""
        lpoly, lpf = self.normalize(lhs)
        rpoly, rpf = self.normalize(rhs)
        assert lpoly.expr.tokens == rpoly.expr.tokens, (
            f"Polynomials not identically equal:\n"
            f"  LHS canon: {' '.join(lpoly.expr.tokens)}\n"
            f"  RHS canon: {' '.join(rpoly.expr.tokens)}"
        )
        return self.trans(lpf, self.sym(rpf))


# ---------------------------------------------------------------------------
# 3. Build `rocaos_invariants.mm`
# ---------------------------------------------------------------------------


CORE_THEOREM_LABELS: tuple[str, ...] = (
    "thm-rotary-enc-dec-c",
    "thm-rotary-enc-dec-theta",
    "thm-rotary-dec-enc",
    "thm-f83-two-mul-42",
    "thm-f83-rotary-enc-dec-c",
    "thm-f83-rotary-enc-dec-theta",
    "thm-counter-rot-c-invariant",
    "thm-counter-rot-theta-covariant",
    "thm-counter-rot-exact-shift",
    "thm-odd-debruijn-step-invertible",
    "thm-cprefix-rot-invariant",
    "thm-cprefix-cross-mode-disjoint",
    "thm-cprefix-chain-disjoint",
    "thm-f83i-mul-re-im",
    "thm-brahmagupta-fibonacci",
    "thm-f83i-brahmagupta-norm",
    "thm-pi-sub-hom",
    "thm-twogear-prefix-telescoping",
    "thm-twogear-inductive-step",
    "thm-fermat16-lo-minus-hi",
    "thm-lthash-3way-merge-comm",
    "thm-lthash-mount-move-cancel",
    "thm-lthash-iblt-diff-verify",
    # Wave 2 (P11-P14)
    "thm-wal-crash-recoverable",
    "thm-wal-no-unlinked-ref",
    "thm-wal-interior-corrupt-zero-mutation",
    "thm-horizon-head-base",
    "thm-horizon-parent-step",
    "thm-horizon-commit-closure",
    "thm-horizon-pin-exempt",
    "thm-horizon-delta-base-chain",
    "thm-sack-at-most-once",
    "thm-sack-delivery-monotone",
    "thm-cornet-stale-epoch-fenced",
    "thm-sack-relay-content-invariant",
    "thm-iblt-insert-step",
    "thm-iblt-erase-step",
    "thm-iblt-overwrite-step",
    "thm-iblt-trace-equals-rebuild",
    "thm-iblt-cached-3way-merge",
    # Waves 3 and 4 (P15-P17)
    "thm-tier-evict-lookup",
    "thm-tier-evict-liveness",
    "thm-tier-cold-reopen",
    "thm-tier-preunlink-no-dangling",
    "thm-snap-pinned-byte-stable",
    "thm-snap-watermark-step",
    "thm-snap-scrub-verdict-stable",
    "thm-snap-backup-clone-stable",
    "thm-snap-scrub-detects",
    "thm-repl-transfer-closes-wants",
    "thm-repl-no-resend",
    "thm-repl-prefix-closed",
    "thm-repl-cas-all-or-nothing",
    "thm-repl-cas-crash-cut-closed",
    # Wave 6.4 (P18-P20)
    "thm-grep-blob-memo",
    "thm-grep-barren-prune",
    "thm-grep-walk-step",
    "thm-grep-nfa-work-step",
    "thm-pin-delta-step",
    "thm-pin-move-closed",
    "thm-pin-replay-readable",
    "thm-spine-subtree-equal",
    "thm-spine-modifies-iff",
    "thm-spine-walk-descends",
    "thm-blame-line-carried",
    "thm-blame-floor-attributes",
)


def build_rocaos_mm() -> str:
    b = MMBuilder()
    b.comment(
        "========================================================================\n"
        "rocaos_invariants.mm -- Zero-Placeholder Metamath Formalization of\n"
        "RoCAOS 64-Byte P=83 Rotary Cells, Unrotatable c-Prefix Mode Guards,\n"
        "F_83[i] 84-Angle Unit Rotors, Odd (2x+b) Steps, Two-Gear Ring Seals,\n"
        "the Wave 2 WAL, horizon GC, SACK and IBLT-cache guards (P11-P14),\n"
        "the Wave 3/4 cold-tier, snapshot and replication guards (P15-P17),\n"
        "and the Wave 6.4 search, delta-pin and path-history guards (P18-P20)\n"
        "========================================================================"
    )
    b.blank()

    # Sorts, logical symbols, ring & module operators (pure 7-bit printable ASCII)
    b.add_c("|-", "wff", "ring", "pair", "solid", "fn")
    b.add_c("(", ")", "->", "~", "/\\", "=", "=p", "=s", "<", ",", ">")
    b.add_c("+", "-", "*", "0", "1", "2", "4", "8", "16", "32", "42", "64", "83", "sq")
    b.add_c("rotU", "rotV", "rotEnc", "app", "prefixTag")
    b.add_c("+s", "-s", "0s", "negS", "pi", "+p", "-p", "pfst")
    b.blank()

    b.add_v("ph", "ps", "ch")
    b.add_v("a", "b", "c", "d", "u", "v", "th", "inv2", "s", "i", "tagA", "tagB", "l0", "lm")
    b.add_v("p1", "p2")
    b.add_v("s0", "s1", "s2", "s3", "x0", "x1", "x2", "x3", "xm", "xn")
    b.add_v("f")
    b.blank()

    ph = b.add_f("f-ph", "wff", "ph")
    ps = b.add_f("f-ps", "wff", "ps")
    ch = b.add_f("f-ch", "wff", "ch")

    va = b.add_f("f-a", "ring", "a")
    vb = b.add_f("f-b", "ring", "b")
    vc = b.add_f("f-c", "ring", "c")
    vd = b.add_f("f-d", "ring", "d")
    vu = b.add_f("f-u", "ring", "u")
    vv = b.add_f("f-v", "ring", "v")
    vth = b.add_f("f-th", "ring", "th")
    vinv2 = b.add_f("f-inv2", "ring", "inv2")
    vs = b.add_f("f-s", "ring", "s")
    vi = b.add_f("f-i", "ring", "i")
    vtagA = b.add_f("f-tagA", "ring", "tagA")
    vtagB = b.add_f("f-tagB", "ring", "tagB")
    vl0 = b.add_f("f-l0", "ring", "l0")
    vlm = b.add_f("f-lm", "ring", "lm")

    vp1 = b.add_f("f-p1", "pair", "p1")
    vp2 = b.add_f("f-p2", "pair", "p2")

    vs0 = b.add_f("f-s0", "solid", "s0")
    vs1 = b.add_f("f-s1", "solid", "s1")
    vs2 = b.add_f("f-s2", "solid", "s2")
    vs3 = b.add_f("f-s3", "solid", "s3")
    vx0 = b.add_f("f-x0", "solid", "x0")
    vx1 = b.add_f("f-x1", "solid", "x1")
    vx2 = b.add_f("f-x2", "solid", "x2")
    vx3 = b.add_f("f-x3", "solid", "x3")
    vxm = b.add_f("f-xm", "solid", "xm")
    vxn = b.add_f("f-xn", "solid", "xn")

    vf = b.add_f("f-f", "fn", "f")
    b.blank()

    # Syntax constructors
    b.comment("--- 1. Syntax Constructors ---")
    b.add_syntax("syn-wi", "wff", "( ph -> ps )")
    b.add_syntax("syn-wn", "wff", "~ ph")
    b.add_syntax("syn-wa", "wff", "( ph /\\ ps )")
    b.add_syntax("syn-weq", "wff", "( a = b )")
    b.add_syntax("syn-weqp", "wff", "( p1 =p p2 )")
    b.add_syntax("syn-weqs", "wff", "( s1 =s s2 )")

    b.add_syntax("syn-0", "ring", "0")
    b.add_syntax("syn-1", "ring", "1")
    b.add_syntax("syn-2", "ring", "2")
    b.add_syntax("syn-4", "ring", "4")
    b.add_syntax("syn-8", "ring", "8")
    b.add_syntax("syn-16", "ring", "16")
    b.add_syntax("syn-32", "ring", "32")
    b.add_syntax("syn-42", "ring", "42")
    b.add_syntax("syn-64", "ring", "64")
    b.add_syntax("syn-83", "ring", "83")

    b.add_syntax("syn-add", "ring", "( a + b )")
    b.add_syntax("syn-sub", "ring", "( a - b )")
    b.add_syntax("syn-neg", "ring", "( - a )")
    b.add_syntax("syn-mul", "ring", "( a * b )")
    b.add_syntax("syn-sq", "ring", "sq ( a )")

    b.add_syntax("syn-rotU", "ring", "rotU ( inv2 , c , th )")
    b.add_syntax("syn-rotV", "ring", "rotV ( inv2 , c , th )")
    b.add_syntax("syn-pair", "pair", "< a , b >")
    b.add_syntax("syn-rotEnc", "pair", "rotEnc ( inv2 , c , th )")
    b.add_syntax("syn-app", "ring", "app ( f , a )")
    b.add_syntax("syn-prefixTag", "ring", "prefixTag ( f , u , v )")

    b.add_syntax("syn-s0", "solid", "0s")
    b.add_syntax("syn-sadd", "solid", "( s1 +s s2 )")
    b.add_syntax("syn-ssub", "solid", "( s1 -s s2 )")
    b.add_syntax("syn-sneg", "solid", "( negS s1 )")
    b.add_syntax("syn-pi", "ring", "pi ( s1 )")
    b.add_syntax("syn-padd", "pair", "( p1 +p p2 )")
    b.add_syntax("syn-psub", "pair", "( p1 -p p2 )")
    b.add_syntax("syn-pfst", "ring", "pfst ( p1 )")
    b.blank()

    def wi(x: Expr, y: Expr) -> Expr:
        return b.syn("syn-wi", ph=x, ps=y)

    def wn(x: Expr) -> Expr:
        return b.syn("syn-wn", ph=x)

    def wa(x: Expr, y: Expr) -> Expr:
        return b.syn("syn-wa", ph=x, ps=y)

    def weqp(x: Expr, y: Expr) -> Expr:
        return b.syn("syn-weqp", p1=x, p2=y)

    def weqs(x: Expr, y: Expr) -> Expr:
        return b.syn("syn-weqs", s1=x, s2=y)

    rk = RingProofToolkit(b)

    # Lukasiewicz propositional axioms + conjunction
    b.comment("--- 2. Lukasiewicz Propositional & Multi-Sorted Equational Logic ---")
    b.add_axiom("ax-1", wi(ph, wi(ps, ph)))
    b.add_axiom("ax-2", wi(wi(ph, wi(ps, ch)), wi(wi(ph, ps), wi(ph, ch))))
    b.add_axiom("ax-3", wi(wi(wn(ph), wn(ps)), wi(ps, ph)))
    b.add_axiom("ax-mp", ps, e_hyps=[("ax-mp.1", ph), ("ax-mp.2", wi(ph, ps))])
    b.add_axiom("ax-and-i", wa(ph, ps), e_hyps=[("ax-and-i.1", ph), ("ax-and-i.2", ps)])
    b.add_axiom("ax-and-el", wi(wa(ph, ps), ph))
    b.add_axiom("ax-and-er", wi(wa(ph, ps), ps))

    # Equality axioms on `ring`, `pair`, and `solid`
    b.add_axiom("ax-eq-refl", rk.eq(va, va))
    b.add_axiom("ax-eq-sym-imp", wi(rk.eq(va, vb), rk.eq(vb, va)))
    b.add_axiom("ax-eq-trans-imp", wi(rk.eq(va, vb), wi(rk.eq(vb, vc), rk.eq(va, vc))))
    b.add_axiom(
        "ax-add-cong",
        rk.eq(rk.add(va, vc), rk.add(vb, vd)),
        e_hyps=[("ax-add-cong.1", rk.eq(va, vb)), ("ax-add-cong.2", rk.eq(vc, vd))],
    )
    b.add_axiom(
        "ax-mul-cong",
        rk.eq(rk.mul(va, vc), rk.mul(vb, vd)),
        e_hyps=[("ax-mul-cong.1", rk.eq(va, vb)), ("ax-mul-cong.2", rk.eq(vc, vd))],
    )
    b.add_axiom("ax-neg-cong", rk.eq(rk.neg(va), rk.neg(vb)), e_hyps=[("ax-neg-cong.1", rk.eq(va, vb))])
    b.add_axiom(
        "ax-app-cong",
        rk.eq(rk.reg(b.syn("syn-app", f=vf, a=va)), rk.reg(b.syn("syn-app", f=vf, a=vb))),
        e_hyps=[("ax-app-cong.1", rk.eq(va, vb))],
    )

    b.add_axiom("ax-eqp-refl", weqp(vp1, vp1))
    b.add_axiom(
        "ax-eqp-trans",
        weqp(vp1, vp2),
        e_hyps=[
            ("ax-eqp-trans.1", weqp(vp1, b.syn("syn-pair", a=va, b=vb))),
            ("ax-eqp-trans.2", weqp(b.syn("syn-pair", a=va, b=vb), vp2)),
        ],
    )
    b.add_axiom(
        "ax-pair-cong",
        weqp(b.syn("syn-pair", a=va, b=vc), b.syn("syn-pair", a=vb, b=vd)),
        e_hyps=[("ax-pair-cong.1", rk.eq(va, vb)), ("ax-pair-cong.2", rk.eq(vc, vd))],
    )
    b.add_axiom(
        "ax-pfst-cong",
        rk.eq(rk.reg(b.syn("syn-pfst", p1=vp1)), rk.reg(b.syn("syn-pfst", p1=vp2))),
        e_hyps=[("ax-pfst-cong.1", weqp(vp1, vp2))],
    )

    b.add_axiom("ax-eqs-refl", weqs(vs1, vs1))
    b.add_axiom("ax-eqs-sym", weqs(vs2, vs1), e_hyps=[("ax-eqs-sym.1", weqs(vs1, vs2))])
    b.add_axiom(
        "ax-eqs-trans",
        weqs(vs1, vs3),
        e_hyps=[("ax-eqs-trans.1", weqs(vs1, vs2)), ("ax-eqs-trans.2", weqs(vs2, vs3))],
    )
    b.add_axiom(
        "ax-sadd-cong",
        weqs(b.syn("syn-sadd", s1=vs1, s2=vx1), b.syn("syn-sadd", s1=vs2, s2=vx2)),
        e_hyps=[("ax-sadd-cong.1", weqs(vs1, vs2)), ("ax-sadd-cong.2", weqs(vx1, vx2))],
    )
    b.add_axiom(
        "ax-sneg-cong",
        weqs(b.syn("syn-sneg", s1=vs1), b.syn("syn-sneg", s1=vs2)),
        e_hyps=[("ax-sneg-cong.1", weqs(vs1, vs2))],
    )
    b.add_axiom(
        "ax-pi-cong",
        rk.eq(rk.reg(b.syn("syn-pi", s1=vs1)), rk.reg(b.syn("syn-pi", s1=vs2))),
        e_hyps=[("ax-pi-cong.1", weqs(vs1, vs2))],
    )
    b.blank()

    # 9 Textbook Commutative Ring Axioms + Definitions
    b.comment("--- 3. Textbook Commutative Ring Axioms & RoCAOS Definitions ---")
    b.add_axiom("ax-add-comm", rk.eq(rk.add(va, vb), rk.add(vb, va)))
    b.add_axiom("ax-add-assoc", rk.eq(rk.add(rk.add(va, vb), vc), rk.add(va, rk.add(vb, vc))))
    b.add_axiom("ax-add-zero", rk.eq(rk.add(va, rk.c0), va))
    b.add_axiom("ax-add-neg", rk.eq(rk.add(va, rk.neg(va)), rk.c0))
    b.add_axiom("ax-mul-comm", rk.eq(rk.mul(va, vb), rk.mul(vb, va)))
    b.add_axiom("ax-mul-assoc", rk.eq(rk.mul(rk.mul(va, vb), vc), rk.mul(va, rk.mul(vb, vc))))
    b.add_axiom("ax-mul-one", rk.eq(rk.mul(va, rk.c1), va))
    b.add_axiom("ax-distrib", rk.eq(rk.mul(va, rk.add(vb, vc)), rk.add(rk.mul(va, vb), rk.mul(va, vc))))
    b.add_axiom("df-sub", rk.eq(rk.sub(va, vb), rk.add(va, rk.neg(vb))))
    b.add_axiom("df-2", rk.eq(rk.c2, rk.add(rk.c1, rk.c1)))
    b.add_axiom("df-sq", rk.eq(rk.sq(va), rk.mul(va, va)))

    # Binary numeral definitions for concrete F_83 (`2 * 42 = 83 + 1`)
    c4 = rk.reg(b.syn("syn-4"))
    c8 = rk.reg(b.syn("syn-8"))
    c16 = rk.reg(b.syn("syn-16"))
    c32 = rk.reg(b.syn("syn-32"))
    c42 = rk.reg(b.syn("syn-42"))
    c64 = rk.reg(b.syn("syn-64"))
    c83 = rk.reg(b.syn("syn-83"))
    b.add_axiom("df-4", rk.eq(c4, rk.add(rk.c2, rk.c2)))
    b.add_axiom("df-8", rk.eq(c8, rk.add(c4, c4)))
    b.add_axiom("df-16", rk.eq(c16, rk.add(c8, c8)))
    b.add_axiom("df-32", rk.eq(c32, rk.add(c16, c16)))
    b.add_axiom("df-64", rk.eq(c64, rk.add(c32, c32)))
    b.add_axiom("df-42", rk.eq(c42, rk.add(c32, rk.add(c8, rk.c2))))
    b.add_axiom("df-83", rk.eq(c83, rk.add(c64, rk.add(c16, rk.add(rk.c2, rk.c1)))))

    # RoCAOS rotary & prefix-tag definitions
    b.add_axiom(
        "df-rot-u",
        rk.eq(rk.reg(b.syn("syn-rotU", inv2=vinv2, c=vc, th=vth)), rk.mul(vinv2, rk.add(vc, vth))),
    )
    b.add_axiom(
        "df-rot-v",
        rk.eq(rk.reg(b.syn("syn-rotV", inv2=vinv2, c=vc, th=vth)), rk.mul(vinv2, rk.sub(vc, vth))),
    )
    b.add_axiom(
        "df-rot-enc",
        weqp(
            b.syn("syn-rotEnc", inv2=vinv2, c=vc, th=vth),
            b.syn(
                "syn-pair",
                a=rk.reg(b.syn("syn-rotU", inv2=vinv2, c=vc, th=vth)),
                b=rk.reg(b.syn("syn-rotV", inv2=vinv2, c=vc, th=vth)),
            ),
        ),
    )
    b.add_axiom(
        "df-prefix-tag",
        rk.eq(
            rk.reg(b.syn("syn-prefixTag", f=vf, u=vu, v=vv)),
            rk.reg(b.syn("syn-app", f=vf, a=rk.add(vu, vv))),
        ),
    )

    # Abelian group `solid` (R^1024) + single additive projection axiom `pi(s1 +s s2) = pi(s1) + pi(s2)`
    s0_const = b.syn("syn-s0")
    b.add_axiom("ax-sadd-comm", weqs(b.syn("syn-sadd", s1=vs1, s2=vs2), b.syn("syn-sadd", s1=vs2, s2=vs1)))
    b.add_axiom(
        "ax-sadd-assoc",
        weqs(
            b.syn("syn-sadd", s1=b.syn("syn-sadd", s1=vs1, s2=vs2), s2=vs3),
            b.syn("syn-sadd", s1=vs1, s2=b.syn("syn-sadd", s1=vs2, s2=vs3)),
        ),
    )
    b.add_axiom("ax-sadd-zero", weqs(b.syn("syn-sadd", s1=vs1, s2=s0_const), vs1))
    b.add_axiom("ax-sadd-neg", weqs(b.syn("syn-sadd", s1=vs1, s2=b.syn("syn-sneg", s1=vs1)), s0_const))
    b.add_axiom(
        "df-ssub",
        weqs(b.syn("syn-ssub", s1=vs1, s2=vs2), b.syn("syn-sadd", s1=vs1, s2=b.syn("syn-sneg", s1=vs2))),
    )
    b.add_axiom(
        "ax-pi-add",
        rk.eq(
            rk.reg(b.syn("syn-pi", s1=b.syn("syn-sadd", s1=vs1, s2=vs2))),
            rk.add(rk.reg(b.syn("syn-pi", s1=vs1)), rk.reg(b.syn("syn-pi", s1=vs2))),
        ),
    )
    b.add_axiom(
        "df-padd",
        weqp(
            b.syn("syn-padd", p1=b.syn("syn-pair", a=va, b=vb), p2=b.syn("syn-pair", a=vc, b=vd)),
            b.syn("syn-pair", a=rk.add(va, vc), b=rk.add(vb, vd)),
        ),
    )
    b.add_axiom(
        "df-psub",
        weqp(
            b.syn("syn-psub", p1=b.syn("syn-pair", a=va, b=vb), p2=b.syn("syn-pair", a=vc, b=vd)),
            b.syn("syn-pair", a=rk.sub(va, vc), b=rk.sub(vb, vd)),
        ),
    )
    b.add_axiom("df-pfst", rk.eq(rk.reg(b.syn("syn-pfst", p1=b.syn("syn-pair", a=va, b=vb))), va))
    b.blank()

    # -----------------------------------------------------------------------
    # 4. Propositional & Foundational Ring Lemmas
    # -----------------------------------------------------------------------
    b.comment("--- 4. Foundational Propositional & Commutative-Ring Lemmas ---")

    def mp(p_ant: Proof, p_imp: Proof, a_ex: Expr, b_ex: Expr) -> Proof:
        return b.apply("ax-mp", {"ph": a_ex, "ps": b_ex}, [p_ant, p_imp])

    # lem-id: |- ( ph -> ph )
    w_ph_ph = wi(ph, ph)
    p_id = mp(
        b.apply("ax-1", {"ph": ph, "ps": ph}),
        mp(
            b.apply("ax-1", {"ph": ph, "ps": w_ph_ph}),
            b.apply("ax-2", {"ph": ph, "ps": w_ph_ph, "ch": ph}),
            wi(ph, wi(w_ph_ph, ph)),
            wi(wi(ph, w_ph_ph), w_ph_ph),
        ),
        wi(ph, w_ph_ph),
        w_ph_ph,
    )
    b.add_theorem("lem-id", w_ph_ph, p_id, doc="Propositional identity `ph -> ph` from ax-1, ax-2.")

    # lem-syl: ph -> ps, ps -> ch |- ph -> ch
    h_syl1 = b.hyp("lem-syl.1", wi(ph, ps))
    h_syl2 = b.hyp("lem-syl.2", wi(ps, ch))
    p_syl_a1 = mp(h_syl2, b.apply("ax-1", {"ph": wi(ps, ch), "ps": ph}), wi(ps, ch), wi(ph, wi(ps, ch)))
    p_syl_a2 = mp(
        p_syl_a1,
        b.apply("ax-2", {"ph": ph, "ps": ps, "ch": ch}),
        wi(ph, wi(ps, ch)),
        wi(wi(ph, ps), wi(ph, ch)),
    )
    p_syl = mp(h_syl1, p_syl_a2, wi(ph, ps), wi(ph, ch))
    b.add_theorem(
        "lem-syl",
        wi(ph, ch),
        p_syl,
        doc="Hypothetical syllogism.",
        e_hyps=[("lem-syl.1", wi(ph, ps)), ("lem-syl.2", wi(ps, ch))],
    )

    def syl(p1: Proof, p2: Proof, x: Expr, y: Expr, z: Expr) -> Proof:
        return b.apply("lem-syl", {"ph": x, "ps": y, "ch": z}, [p1, p2])

    # lem-notnotr: |- ( ~ ~ ph -> ph )
    n1 = wn(ph)
    n2 = wn(n1)
    n3 = wn(n2)
    n4 = wn(n3)
    p_nn1 = b.apply("ax-1", {"ph": n2, "ps": n4})
    p_nn2 = b.apply("ax-3", {"ph": n3, "ps": n1})
    p_nn3 = syl(p_nn1, p_nn2, n2, wi(n4, n2), wi(n1, n3))
    p_nn4 = b.apply("ax-3", {"ph": ph, "ps": n2})
    p_nn5 = syl(p_nn3, p_nn4, n2, wi(n1, n3), wi(n2, ph))
    p_nn6 = mp(
        p_nn5,
        b.apply("ax-2", {"ph": n2, "ps": n2, "ch": ph}),
        wi(n2, wi(n2, ph)),
        wi(wi(n2, n2), wi(n2, ph)),
    )
    p_notnotr = mp(b.apply("lem-id", {"ph": n2}), p_nn6, wi(n2, n2), wi(n2, ph))
    b.add_theorem("lem-notnotr", wi(n2, ph), p_notnotr, doc="Double-negation elimination `~ ~ ph -> ph`.")

    # lem-notnot1: |- ( ph -> ~ ~ ph )
    p_notnot1 = mp(
        b.apply("lem-notnotr", {"ph": n1}),
        b.apply("ax-3", {"ph": n2, "ps": ph}),
        wi(n3, n1),
        wi(ph, n2),
    )
    b.add_theorem("lem-notnot1", wi(ph, n2), p_notnot1, doc="Double-negation introduction `ph -> ~ ~ ph`.")

    # lem-mt (Modus Tollens): ~ ps, ( ph -> ps ) |- ~ ph
    h_mt1 = b.hyp("lem-mt.1", wn(ps))
    h_mt2 = b.hyp("lem-mt.2", wi(ph, ps))
    p_mt_a = syl(h_mt2, b.apply("lem-notnot1", {"ph": ps}), ph, ps, wn(wn(ps)))
    p_mt_b = syl(b.apply("lem-notnotr", {"ph": ph}), p_mt_a, wn(wn(ph)), ph, wn(wn(ps)))
    p_mt_c = mp(
        p_mt_b,
        b.apply("ax-3", {"ph": wn(ph), "ps": wn(ps)}),
        wi(wn(wn(ph)), wn(wn(ps))),
        wi(wn(ps), wn(ph)),
    )
    p_mt = mp(h_mt1, p_mt_c, wn(ps), wn(ph))
    b.add_theorem(
        "lem-mt",
        wn(ph),
        p_mt,
        doc="Modus Tollens derived purely from Lukasiewicz ax-1..3.",
        e_hyps=[("lem-mt.1", wn(ps)), ("lem-mt.2", wi(ph, ps))],
    )

    # Rule forms of ring equality symmetry and transitivity
    h_sym = b.hyp("lem-eq-sym.1", rk.eq(va, vb))
    b.add_theorem(
        "lem-eq-sym",
        rk.eq(vb, va),
        mp(h_sym, b.apply("ax-eq-sym-imp", {"a": va, "b": vb}), rk.eq(va, vb), rk.eq(vb, va)),
        doc="Rule form of ring equality symmetry.",
        e_hyps=[("lem-eq-sym.1", rk.eq(va, vb))],
    )

    h_tr1 = b.hyp("lem-eq-trans.1", rk.eq(va, vb))
    h_tr2 = b.hyp("lem-eq-trans.2", rk.eq(vb, vc))
    p_tr_mid = mp(
        h_tr1,
        b.apply("ax-eq-trans-imp", {"a": va, "b": vb, "c": vc}),
        rk.eq(va, vb),
        wi(rk.eq(vb, vc), rk.eq(va, vc)),
    )
    b.add_theorem(
        "lem-eq-trans",
        rk.eq(va, vc),
        mp(h_tr2, p_tr_mid, rk.eq(vb, vc), rk.eq(va, vc)),
        doc="Rule form of ring equality transitivity.",
        e_hyps=[("lem-eq-trans.1", rk.eq(va, vb)), ("lem-eq-trans.2", rk.eq(vb, vc))],
    )

    # Congruence for `-` and `sq`
    h_sc1 = b.hyp("lem-sub-cong.1", rk.eq(va, vb))
    h_sc2 = b.hyp("lem-sub-cong.2", rk.eq(vc, vd))
    b.add_theorem(
        "lem-sub-cong",
        rk.eq(rk.sub(va, vc), rk.sub(vb, vd)),
        rk.chain(
            b.apply("df-sub", {"a": va, "b": vc}),
            rk.cong_add(h_sc1, rk.cong_neg(h_sc2)),
            rk.sym(b.apply("df-sub", {"a": vb, "b": vd})),
        ),
        doc="Subtraction congruence.",
        e_hyps=[("lem-sub-cong.1", rk.eq(va, vb)), ("lem-sub-cong.2", rk.eq(vc, vd))],
    )

    h_sqc = b.hyp("lem-sq-cong.1", rk.eq(va, vb))
    b.add_theorem(
        "lem-sq-cong",
        rk.eq(rk.sq(va), rk.sq(vb)),
        rk.chain(
            b.apply("df-sq", {"a": va}),
            rk.cong_mul(h_sqc, h_sqc),
            rk.sym(b.apply("df-sq", {"a": vb})),
        ),
        doc="Square congruence.",
        e_hyps=[("lem-sq-cong.1", rk.eq(va, vb))],
    )

    # Core ring base lemmas required by `RingProofToolkit.normalize`
    b.add_theorem(
        "lem-zero-add",
        rk.eq(rk.add(rk.c0, va), va),
        rk.trans(b.apply("ax-add-comm", {"a": rk.c0, "b": va}), b.apply("ax-add-zero", {"a": va})),
        doc="Left additive identity `0 + a = a`.",
    )
    b.add_theorem(
        "lem-neg-add",
        rk.eq(rk.add(rk.neg(va), va), rk.c0),
        rk.trans(b.apply("ax-add-comm", {"a": rk.neg(va), "b": va}), b.apply("ax-add-neg", {"a": va})),
        doc="Left additive inverse `(- a) + a = 0`.",
    )
    b.add_theorem(
        "lem-one-mul",
        rk.eq(rk.mul(rk.c1, va), va),
        rk.trans(b.apply("ax-mul-comm", {"a": rk.c1, "b": va}), b.apply("ax-mul-one", {"a": va})),
        doc="Left multiplicative identity `1 * a = a`.",
    )
    b.add_theorem(
        "lem-distrib-r",
        rk.eq(rk.mul(rk.add(va, vb), vc), rk.add(rk.mul(va, vc), rk.mul(vb, vc))),
        rk.chain(
            b.apply("ax-mul-comm", {"a": rk.add(va, vb), "b": vc}),
            b.apply("ax-distrib", {"a": vc, "b": va, "c": vb}),
            rk.cong_add(
                b.apply("ax-mul-comm", {"a": vc, "b": va}),
                b.apply("ax-mul-comm", {"a": vc, "b": vb}),
            ),
        ),
        doc="Right distributivity `(a + b) * c = (a * c) + (b * c)`.",
    )
    b.add_theorem(
        "lem-add-left-comm",
        rk.eq(rk.add(va, rk.add(vb, vc)), rk.add(vb, rk.add(va, vc))),
        rk.chain(
            rk.sym(b.apply("ax-add-assoc", {"a": va, "b": vb, "c": vc})),
            rk.cong_add_l(b.apply("ax-add-comm", {"a": va, "b": vb}), vc),
            b.apply("ax-add-assoc", {"a": vb, "b": va, "c": vc}),
        ),
        doc="Left-commutativity of addition `a + (b + c) = b + (a + c)`.",
    )
    b.add_theorem(
        "lem-mul-left-comm",
        rk.eq(rk.mul(va, rk.mul(vb, vc)), rk.mul(vb, rk.mul(va, vc))),
        rk.chain(
            rk.sym(b.apply("ax-mul-assoc", {"a": va, "b": vb, "c": vc})),
            rk.cong_mul_l(b.apply("ax-mul-comm", {"a": va, "b": vb}), vc),
            b.apply("ax-mul-assoc", {"a": vb, "b": va, "c": vc}),
        ),
        doc="Left-commutativity of multiplication `a * (b * c) = b * (a * c)`.",
    )
    b.add_theorem(
        "lem-cancel-head-pn",
        rk.eq(rk.add(va, rk.add(rk.neg(va), vb)), vb),
        rk.chain(
            rk.sym(b.apply("ax-add-assoc", {"a": va, "b": rk.neg(va), "c": vb})),
            rk.cong_add_l(b.apply("ax-add-neg", {"a": va}), vb),
            b.apply("lem-zero-add", {"a": vb}),
        ),
        doc="Head cancellation `a + ((- a) + b) = b`.",
    )
    b.add_theorem(
        "lem-cancel-head-np",
        rk.eq(rk.add(rk.neg(va), rk.add(va, vb)), vb),
        rk.chain(
            rk.sym(b.apply("ax-add-assoc", {"a": rk.neg(va), "b": va, "c": vb})),
            rk.cong_add_l(b.apply("lem-neg-add", {"a": va}), vb),
            b.apply("lem-zero-add", {"a": vb}),
        ),
        doc="Head cancellation `(- a) + (a + b) = b`.",
    )

    # lem-add-cancel-r: (a + b) = (c + b) |- a = c (helper to derive mul-zero & neg laws cleanly)
    h_acr = b.hyp("lem-add-cancel-r.1", rk.eq(rk.add(va, vb), rk.add(vc, vb)))
    b.add_theorem(
        "lem-add-cancel-r",
        rk.eq(va, vc),
        rk.chain(
            rk.sym(b.apply("ax-add-zero", {"a": va})),
            rk.cong_add_r(va, rk.sym(b.apply("ax-add-neg", {"a": vb}))),
            rk.sym(b.apply("ax-add-assoc", {"a": va, "b": vb, "c": rk.neg(vb)})),
            rk.cong_add_l(h_acr, rk.neg(vb)),
            b.apply("ax-add-assoc", {"a": vc, "b": vb, "c": rk.neg(vb)}),
            rk.cong_add_r(vc, b.apply("ax-add-neg", {"a": vb})),
            b.apply("ax-add-zero", {"a": vc}),
        ),
        doc="Right additive cancellation `(a + b) = (c + b) => a = c`.",
        e_hyps=[("lem-add-cancel-r.1", rk.eq(rk.add(va, vb), rk.add(vc, vb)))],
    )

    # lem-mul-zero: a * 0 = 0 (from a*0 + a*0 = a*(0 + 0) = a*0 = 0 + a*0)
    a0 = rk.mul(va, rk.c0)
    p_a0_dup = rk.chain(
        rk.sym(b.apply("ax-distrib", {"a": va, "b": rk.c0, "c": rk.c0})),
        rk.cong_mul_r(va, b.apply("ax-add-zero", {"a": rk.c0})),
        rk.sym(b.apply("lem-zero-add", {"a": a0})),
    )
    b.add_theorem(
        "lem-mul-zero",
        rk.eq(a0, rk.c0),
        b.apply("lem-add-cancel-r", {"a": a0, "b": a0, "c": rk.c0}, [p_a0_dup]),
        doc="Right zero annihilation `a * 0 = 0`.",
    )
    b.add_theorem(
        "lem-zero-mul",
        rk.eq(rk.mul(rk.c0, va), rk.c0),
        rk.trans(b.apply("ax-mul-comm", {"a": rk.c0, "b": va}), b.apply("lem-mul-zero", {"a": va})),
        doc="Left zero annihilation `0 * a = 0`.",
    )

    # lem-neg-unique: (a + b) = 0 |- a = (- b)
    h_nu = b.hyp("lem-neg-unique.1", rk.eq(rk.add(va, vb), rk.c0))
    p_nu_eq = rk.trans(h_nu, rk.sym(b.apply("lem-neg-add", {"a": vb})))
    b.add_theorem(
        "lem-neg-unique",
        rk.eq(va, rk.neg(vb)),
        b.apply("lem-add-cancel-r", {"a": va, "b": vb, "c": rk.neg(vb)}, [p_nu_eq]),
        doc="Uniqueness of additive inverse `(a + b) = 0 => a = (- b)`.",
        e_hyps=[("lem-neg-unique.1", rk.eq(rk.add(va, vb), rk.c0))],
    )

    # lem-neg-zero: (- 0) = 0
    b.add_theorem(
        "lem-neg-zero",
        rk.eq(rk.neg(rk.c0), rk.c0),
        rk.sym(
            b.apply(
                "lem-neg-unique",
                {"a": rk.c0, "b": rk.c0},
                [b.apply("ax-add-zero", {"a": rk.c0})],
            )
        ),
        doc="Zero is its own additive inverse `(- 0) = 0`.",
    )

    # lem-neg-neg: (- (- a)) = a
    b.add_theorem(
        "lem-neg-neg",
        rk.eq(rk.neg(rk.neg(va)), va),
        rk.sym(
            b.apply(
                "lem-neg-unique",
                {"a": va, "b": rk.neg(va)},
                [b.apply("ax-add-neg", {"a": va})],
            )
        ),
        doc="Double additive inverse `(- (- a)) = a`.",
    )

    # lem-mul-neg-r: a * (- b) = - (a * b)
    p_mnr_sum = rk.chain(
        rk.sym(b.apply("ax-distrib", {"a": va, "b": rk.neg(vb), "c": vb})),
        rk.cong_mul_r(va, b.apply("lem-neg-add", {"a": vb})),
        b.apply("lem-mul-zero", {"a": va}),
    )
    b.add_theorem(
        "lem-mul-neg-r",
        rk.eq(rk.mul(va, rk.neg(vb)), rk.neg(rk.mul(va, vb))),
        b.apply("lem-neg-unique", {"a": rk.mul(va, rk.neg(vb)), "b": rk.mul(va, vb)}, [p_mnr_sum]),
        doc="Right sign extraction `a * (- b) = - (a * b)`.",
    )
    b.add_theorem(
        "lem-mul-neg-l",
        rk.eq(rk.mul(rk.neg(va), vb), rk.neg(rk.mul(va, vb))),
        rk.chain(
            b.apply("ax-mul-comm", {"a": rk.neg(va), "b": vb}),
            b.apply("lem-mul-neg-r", {"a": vb, "b": va}),
            rk.cong_neg(b.apply("ax-mul-comm", {"a": vb, "b": va})),
        ),
        doc="Left sign extraction `(- a) * b = - (a * b)`.",
    )
    b.add_theorem(
        "lem-neg-mul-neg",
        rk.eq(rk.mul(rk.neg(va), rk.neg(vb)), rk.mul(va, vb)),
        rk.chain(
            b.apply("lem-mul-neg-l", {"a": va, "b": rk.neg(vb)}),
            rk.cong_neg(b.apply("lem-mul-neg-r", {"a": va, "b": vb})),
            b.apply("lem-neg-neg", {"a": rk.mul(va, vb)}),
        ),
        doc="Sign cancellation `(- a) * (- b) = a * b`.",
    )

    # lem-neg-distrib: - (a + b) = (- a) + (- b)
    p_nd_sum = rk.chain(
        b.apply("ax-add-assoc", {"a": rk.neg(va), "b": rk.neg(vb), "c": rk.add(va, vb)}),
        rk.cong_add_r(
            rk.neg(va),
            rk.trans(
                b.apply("lem-add-left-comm", {"a": rk.neg(vb), "b": va, "c": vb}),
                rk.trans(
                    rk.cong_add_r(va, b.apply("lem-neg-add", {"a": vb})),
                    b.apply("ax-add-zero", {"a": va}),
                ),
            ),
        ),
        b.apply("lem-neg-add", {"a": va}),
    )
    b.add_theorem(
        "lem-neg-distrib",
        rk.eq(rk.neg(rk.add(va, vb)), rk.add(rk.neg(va), rk.neg(vb))),
        rk.sym(
            b.apply(
                "lem-neg-unique",
                {"a": rk.add(rk.neg(va), rk.neg(vb)), "b": rk.add(va, vb)},
                [p_nd_sum],
            )
        ),
        doc="Negation distributes over addition `- (a + b) = (- a) + (- b)`.",
    )

    # -----------------------------------------------------------------------
    # 5. Family 1: Exact Rotary Bijection & Concrete P = 83, inv2 = 42
    # -----------------------------------------------------------------------
    b.comment("--- 5. Family 1: Exact Rotary Bijection & Concrete P=83 Instantiation ---")

    rot_u = rk.reg(b.syn("syn-rotU", inv2=vinv2, c=vc, th=vth))
    rot_v = rk.reg(b.syn("syn-rotV", inv2=vinv2, c=vc, th=vth))
    two_inv2 = rk.mul(rk.c2, vinv2)

    # Universal polynomial lemmas: rotU + rotV = (2 * inv2) * c, rotU - rotV = (2 * inv2) * th
    b.add_theorem(
        "lem-rotary-sum-poly",
        rk.eq(rk.add(rot_u, rot_v), rk.mul(two_inv2, vc)),
        rk.chain(
            rk.cong_add(
                b.apply("df-rot-u", {"inv2": vinv2, "c": vc, "th": vth}),
                b.apply("df-rot-v", {"inv2": vinv2, "c": vc, "th": vth}),
            ),
            rk.prove_poly_eq(
                rk.add(rk.mul(vinv2, rk.add(vc, vth)), rk.mul(vinv2, rk.sub(vc, vth))),
                rk.mul(two_inv2, vc),
            ),
        ),
        doc="Universal ring identity `rotU(inv2, c, th) + rotV(inv2, c, th) = (2 * inv2) * c`.",
    )
    b.add_theorem(
        "lem-rotary-diff-poly",
        rk.eq(rk.sub(rot_u, rot_v), rk.mul(two_inv2, vth)),
        rk.chain(
            rk.cong_sub(
                b.apply("df-rot-u", {"inv2": vinv2, "c": vc, "th": vth}),
                b.apply("df-rot-v", {"inv2": vinv2, "c": vc, "th": vth}),
            ),
            rk.prove_poly_eq(
                rk.sub(rk.mul(vinv2, rk.add(vc, vth)), rk.mul(vinv2, rk.sub(vc, vth))),
                rk.mul(two_inv2, vth),
            ),
        ),
        doc="Universal ring identity `rotU(inv2, c, th) - rotV(inv2, c, th) = (2 * inv2) * th`.",
    )

    # thm-rotary-enc-dec-c
    e_inv2_c = b.hyp("thm-rotary-enc-dec-c.1", rk.eq(two_inv2, rk.c1))
    b.add_theorem(
        "thm-rotary-enc-dec-c",
        rk.eq(rk.add(rot_u, rot_v), vc),
        rk.chain(
            b.apply("lem-rotary-sum-poly", {"inv2": vinv2, "c": vc, "th": vth}),
            rk.cong_mul_l(e_inv2_c, vc),
            b.apply("lem-one-mul", {"a": vc}),
        ),
        doc=(
            "RoCAOS Theorem 1a (Rotary Encode->Decode Content Sum): over any commutative\n"
            "ring with `2 * inv2 = 1`, `u = inv2*(c + th)` and `v = inv2*(c - th)` satisfy `u + v = c`."
        ),
        e_hyps=[("thm-rotary-enc-dec-c.1", rk.eq(two_inv2, rk.c1))],
    )

    # thm-rotary-enc-dec-theta
    e_inv2_th = b.hyp("thm-rotary-enc-dec-theta.1", rk.eq(two_inv2, rk.c1))
    b.add_theorem(
        "thm-rotary-enc-dec-theta",
        rk.eq(rk.sub(rot_u, rot_v), vth),
        rk.chain(
            b.apply("lem-rotary-diff-poly", {"inv2": vinv2, "c": vc, "th": vth}),
            rk.cong_mul_l(e_inv2_th, vth),
            b.apply("lem-one-mul", {"a": vth}),
        ),
        doc=(
            "RoCAOS Theorem 1b (Rotary Encode->Decode Phase Difference): over any commutative\n"
            "ring with `2 * inv2 = 1`, `u = inv2*(c + th)` and `v = inv2*(c - th)` satisfy `u - v = th`."
        ),
        e_hyps=[("thm-rotary-enc-dec-theta.1", rk.eq(two_inv2, rk.c1))],
    )

    # thm-rotary-dec-enc (`enc(u + v, u - v) = < u , v >`)
    uv_sum = rk.add(vu, vv)
    uv_diff = rk.sub(vu, vv)
    rot_u_uv = rk.reg(b.syn("syn-rotU", inv2=vinv2, c=uv_sum, th=uv_diff))
    rot_v_uv = rk.reg(b.syn("syn-rotV", inv2=vinv2, c=uv_sum, th=uv_diff))
    e_inv2_de = b.hyp("thm-rotary-dec-enc.1", rk.eq(two_inv2, rk.c1))
    p_rec_u = rk.chain(
        b.apply("df-rot-u", {"inv2": vinv2, "c": uv_sum, "th": uv_diff}),
        rk.prove_poly_eq(rk.mul(vinv2, rk.add(uv_sum, uv_diff)), rk.mul(two_inv2, vu)),
        rk.cong_mul_l(e_inv2_de, vu),
        b.apply("lem-one-mul", {"a": vu}),
    )
    p_rec_v = rk.chain(
        b.apply("df-rot-v", {"inv2": vinv2, "c": uv_sum, "th": uv_diff}),
        rk.prove_poly_eq(rk.mul(vinv2, rk.sub(uv_sum, uv_diff)), rk.mul(two_inv2, vv)),
        rk.cong_mul_l(e_inv2_de, vv),
        b.apply("lem-one-mul", {"a": vv}),
    )
    p_pair_uv = b.apply(
        "ax-pair-cong",
        {"a": rot_u_uv, "b": vu, "c": rot_v_uv, "d": vv},
        [p_rec_u, p_rec_v],
    )
    p_dec_enc = b.apply(
        "ax-eqp-trans",
        {
            "p1": b.syn("syn-rotEnc", inv2=vinv2, c=uv_sum, th=uv_diff),
            "p2": b.syn("syn-pair", a=vu, b=vv),
            "a": rot_u_uv,
            "b": rot_v_uv,
        },
        [b.apply("df-rot-enc", {"inv2": vinv2, "c": uv_sum, "th": uv_diff}), p_pair_uv],
    )
    b.add_theorem(
        "thm-rotary-dec-enc",
        weqp(b.syn("syn-rotEnc", inv2=vinv2, c=uv_sum, th=uv_diff), b.syn("syn-pair", a=vu, b=vv)),
        p_dec_enc,
        doc=(
            "RoCAOS Theorem 1c (Rotary Decode->Encode Inverse Bijection): over any commutative\n"
            "ring with `2 * inv2 = 1`, `rotEnc(inv2, u + v, u - v) =p < u , v >`."
        ),
        e_hyps=[("thm-rotary-dec-enc.1", rk.eq(two_inv2, rk.c1))],
    )

    # Concrete binary-limb proof that `2 * 42 = 83 + 1` in any ring, and `2 * 42 = 1` in F_83 (`83 = 0`)
    b.add_theorem(
        "lem-two-mul-double",
        rk.eq(rk.mul(rk.c2, va), rk.add(va, va)),
        rk.prove_poly_eq(rk.mul(rk.c2, va), rk.add(va, va)),
        doc="Doubling identity `2 * a = a + a`.",
    )
    p_2_32_64 = rk.trans(
        b.apply("lem-two-mul-double", {"a": c32}), rk.sym(b.apply("df-64", {}))
    )
    p_2_8_16 = rk.trans(
        b.apply("lem-two-mul-double", {"a": c8}), rk.sym(b.apply("df-16", {}))
    )
    p_2_2_4 = rk.trans(
        b.apply("lem-two-mul-double", {"a": rk.c2}), rk.sym(b.apply("df-4", {}))
    )
    # 2 * 42 = 2 * (32 + (8 + 2)) = 2*32 + (2*8 + 2*2) = 64 + (16 + 4) = 83 + 1
    p_2_mul_42_84 = rk.chain(
        rk.cong_mul_r(rk.c2, b.apply("df-42", {})),
        b.apply("ax-distrib", {"a": rk.c2, "b": c32, "c": rk.add(c8, rk.c2)}),
        rk.cong_add(p_2_32_64, b.apply("ax-distrib", {"a": rk.c2, "b": c8, "c": rk.c2})),
        rk.cong_add_r(c64, rk.cong_add(p_2_8_16, p_2_2_4)),
        rk.cong_add_r(c64, rk.cong_add_r(c16, b.apply("df-4", {}))),
        rk.cong_add_r(c64, rk.cong_add_r(c16, rk.cong_add_r(rk.c2, b.apply("df-2", {})))),
        rk.prove_poly_eq(
            rk.add(c64, rk.add(c16, rk.add(rk.c2, rk.add(rk.c1, rk.c1)))),
            rk.add(rk.add(c64, rk.add(c16, rk.add(rk.c2, rk.c1))), rk.c1),
        ),
        rk.cong_add_l(rk.sym(b.apply("df-83", {})), rk.c1),
    )
    b.add_theorem(
        "lem-ring-2-mul-42-eq-84",
        rk.eq(rk.mul(rk.c2, c42), rk.add(c83, rk.c1)),
        p_2_mul_42_84,
        doc="Exact binary-limb ring proof that `2 * 42 = 83 + 1` with zero numerical axioms.",
    )

    e_f83 = b.hyp("thm-f83-two-mul-42.1", rk.eq(c83, rk.c0))
    b.add_theorem(
        "thm-f83-two-mul-42",
        rk.eq(rk.mul(rk.c2, c42), rk.c1),
        rk.chain(
            b.apply("lem-ring-2-mul-42-eq-84", {}),
            rk.cong_add_l(e_f83, rk.c1),
            b.apply("lem-zero-add", {"a": rk.c1}),
        ),
        doc="Concrete F_83 unit certificate: under `83 = 0`, `2 * 42 = 1`.",
        e_hyps=[("thm-f83-two-mul-42.1", rk.eq(c83, rk.c0))],
    )

    e_f83_c = b.hyp("thm-f83-rotary-enc-dec-c.1", rk.eq(c83, rk.c0))
    b.add_theorem(
        "thm-f83-rotary-enc-dec-c",
        rk.eq(
            rk.add(
                rk.reg(b.syn("syn-rotU", inv2=c42, c=vc, th=vth)),
                rk.reg(b.syn("syn-rotV", inv2=c42, c=vc, th=vth)),
            ),
            vc,
        ),
        b.apply(
            "thm-rotary-enc-dec-c",
            {"inv2": c42, "c": vc, "th": vth},
            [b.apply("thm-f83-two-mul-42", {}, [e_f83_c])],
        ),
        doc="Instantiated F_83 (`83 = 0`, `inv2 = 42`) rotary sum reconstruction `u + v = c`.",
        e_hyps=[("thm-f83-rotary-enc-dec-c.1", rk.eq(c83, rk.c0))],
    )

    e_f83_th = b.hyp("thm-f83-rotary-enc-dec-theta.1", rk.eq(c83, rk.c0))
    b.add_theorem(
        "thm-f83-rotary-enc-dec-theta",
        rk.eq(
            rk.sub(
                rk.reg(b.syn("syn-rotU", inv2=c42, c=vc, th=vth)),
                rk.reg(b.syn("syn-rotV", inv2=c42, c=vc, th=vth)),
            ),
            vth,
        ),
        b.apply(
            "thm-rotary-enc-dec-theta",
            {"inv2": c42, "c": vc, "th": vth},
            [b.apply("thm-f83-two-mul-42", {}, [e_f83_th])],
        ),
        doc="Instantiated F_83 (`83 = 0`, `inv2 = 42`) rotary phase reconstruction `u - v = th`.",
        e_hyps=[("thm-f83-rotary-enc-dec-theta.1", rk.eq(c83, rk.c0))],
    )

    # -----------------------------------------------------------------------
    # 6. Family 2: Counter-Rotation Invariance, Covariance & Odd (2x+b) Steps
    # -----------------------------------------------------------------------
    b.comment("--- 6. Family 2: Counter-Rotation Invariance, Covariance & Odd Ring Steps ---")

    u_plus_d = rk.add(vu, vd)
    v_minus_d = rk.sub(vv, vd)

    b.add_theorem(
        "thm-counter-rot-c-invariant",
        rk.eq(rk.add(u_plus_d, v_minus_d), rk.add(vu, vv)),
        rk.prove_poly_eq(rk.add(u_plus_d, v_minus_d), rk.add(vu, vv)),
        doc=(
            "RoCAOS Theorem 2a (Counter-Rotation Content Invariance): under Rot_d(u, v) = (u+d, v-d),\n"
            "the content sum `(u + d) + (v - d) = u + v` is strictly invariant."
        ),
    )

    b.add_theorem(
        "thm-counter-rot-theta-covariant",
        rk.eq(rk.sub(u_plus_d, v_minus_d), rk.add(rk.sub(vu, vv), rk.mul(rk.c2, vd))),
        rk.prove_poly_eq(rk.sub(u_plus_d, v_minus_d), rk.add(rk.sub(vu, vv), rk.mul(rk.c2, vd))),
        doc=(
            "RoCAOS Theorem 2b (Counter-Rotation Phase Covariance): under Rot_d(u, v) = (u+d, v-d),\n"
            "the rotary phase transforms covariantly as `(u + d) - (v - d) = (u - v) + 2*d`."
        ),
    )

    inv2_s = rk.mul(vinv2, vs)
    e_inv2_sh = b.hyp("thm-counter-rot-exact-shift.1", rk.eq(two_inv2, rk.c1))
    b.add_theorem(
        "thm-counter-rot-exact-shift",
        rk.eq(rk.sub(rk.add(vu, inv2_s), rk.sub(vv, inv2_s)), rk.add(rk.sub(vu, vv), vs)),
        rk.chain(
            b.apply("thm-counter-rot-theta-covariant", {"u": vu, "v": vv, "d": inv2_s}),
            rk.cong_add_r(
                rk.sub(vu, vv),
                rk.chain(
                    rk.sym(b.apply("ax-mul-assoc", {"a": rk.c2, "b": vinv2, "c": vs})),
                    rk.cong_mul_l(e_inv2_sh, vs),
                    b.apply("lem-one-mul", {"a": vs}),
                ),
            ),
        ),
        doc=(
            "RoCAOS Theorem 2c (Exact Phase Dial Shift): setting `d = inv2 * s` under `2 * inv2 = 1`\n"
            "rotates phase by exact `+ s` (`(u + inv2*s) - (v - inv2*s) = (u - v) + s`)."
        ),
        e_hyps=[("thm-counter-rot-exact-shift.1", rk.eq(two_inv2, rk.c1))],
    )

    # Bram's odd-modulus `(2x + b)` de Bruijn step invertibility (`inv2 * ((2*a + b) - b) = a`)
    e_inv2_db = b.hyp("thm-odd-debruijn-step-invertible.1", rk.eq(two_inv2, rk.c1))
    step_2a_b = rk.add(rk.mul(rk.c2, va), vb)
    b.add_theorem(
        "thm-odd-debruijn-step-invertible",
        rk.eq(rk.mul(vinv2, rk.sub(step_2a_b, vb)), va),
        rk.chain(
            rk.prove_poly_eq(rk.mul(vinv2, rk.sub(step_2a_b, vb)), rk.mul(two_inv2, va)),
            rk.cong_mul_l(e_inv2_db, va),
            b.apply("lem-one-mul", {"a": va}),
        ),
        doc=(
            "Odd de Bruijn `(2*a + b)` Owner Persistence: whenever `2 * inv2 = 1` (`gcd(2, P) = 1`),\n"
            "`inv2 * ((2*a + b) - b) = a` recovers predecessor `a` losslessly without shift erasure."
        ),
        e_hyps=[("thm-odd-debruijn-step-invertible.1", rk.eq(two_inv2, rk.c1))],
    )

    # -----------------------------------------------------------------------
    # 7. Family 3: Unrotatable `c`-Prefix Non-Impersonation
    # -----------------------------------------------------------------------
    b.comment("--- 7. Family 3: Unrotatable c-Prefix Mode Non-Impersonation ---")

    ptag_uv = rk.reg(b.syn("syn-prefixTag", f=vf, u=vu, v=vv))
    ptag_rot = rk.reg(b.syn("syn-prefixTag", f=vf, u=u_plus_d, v=v_minus_d))

    b.add_theorem(
        "thm-cprefix-rot-invariant",
        rk.eq(ptag_rot, ptag_uv),
        rk.chain(
            b.apply("df-prefix-tag", {"f": vf, "u": u_plus_d, "v": v_minus_d}),
            b.apply(
                "ax-app-cong",
                {"f": vf, "a": rk.add(u_plus_d, v_minus_d), "b": rk.add(vu, vv)},
                [b.apply("thm-counter-rot-c-invariant", {"u": vu, "v": vv, "d": vd})],
            ),
            rk.sym(b.apply("df-prefix-tag", {"f": vf, "u": vu, "v": vv})),
        ),
        doc="Because `prefixTag(f, u, v) = f(u + v)` factors through `c = u + v`, it is rotation-invariant.",
    )

    e_modeA = b.hyp("thm-cprefix-cross-mode-disjoint.1", rk.eq(ptag_uv, vtagA))
    e_disj = b.hyp("thm-cprefix-cross-mode-disjoint.2", wn(rk.eq(vtagA, vtagB)))
    p_tagA_eq_rot = rk.sym(
        rk.trans(b.apply("thm-cprefix-rot-invariant", {"f": vf, "u": vu, "v": vv, "d": vd}), e_modeA)
    )
    p_imp_eq = mp(
        p_tagA_eq_rot,
        b.apply("ax-eq-trans-imp", {"a": vtagA, "b": ptag_rot, "c": vtagB}),
        rk.eq(vtagA, ptag_rot),
        wi(rk.eq(ptag_rot, vtagB), rk.eq(vtagA, vtagB)),
    )
    b.add_theorem(
        "thm-cprefix-cross-mode-disjoint",
        wn(rk.eq(ptag_rot, vtagB)),
        b.apply(
            "lem-mt",
            {"ph": rk.eq(ptag_rot, vtagB), "ps": rk.eq(vtagA, vtagB)},
            [e_disj, p_imp_eq],
        ),
        doc=(
            "RoCAOS Theorem 3 (Unrotatable c-Prefix Cross-Mode Non-Impersonation): a cell in\n"
            "mode family A (`prefixTag(f, u, v) = tagA`) can never reach a distinct mode family B\n"
            "(`~(tagA = tagB)`) under any counter-rotation `Rot_d(u, v) = (u + d, v - d)`."
        ),
        e_hyps=[
            ("thm-cprefix-cross-mode-disjoint.1", rk.eq(ptag_uv, vtagA)),
            ("thm-cprefix-cross-mode-disjoint.2", wn(rk.eq(vtagA, vtagB))),
        ],
    )

    # Sequential two-step / inductive chain non-impersonation `Rot_s(Rot_d(u, v))`
    u_rot2 = rk.add(u_plus_d, vs)
    v_rot2 = rk.sub(v_minus_d, vs)
    ptag_rot2 = rk.reg(b.syn("syn-prefixTag", f=vf, u=u_rot2, v=v_rot2))
    e_ch_modeA = b.hyp("thm-cprefix-chain-disjoint.1", rk.eq(ptag_uv, vtagA))
    e_ch_disj = b.hyp("thm-cprefix-chain-disjoint.2", wn(rk.eq(vtagA, vtagB)))
    p_rot1_tagA = rk.trans(
        b.apply("thm-cprefix-rot-invariant", {"f": vf, "u": vu, "v": vv, "d": vd}),
        e_ch_modeA,
    )
    b.add_theorem(
        "thm-cprefix-chain-disjoint",
        wn(rk.eq(ptag_rot2, vtagB)),
        b.apply(
            "thm-cprefix-cross-mode-disjoint",
            {"f": vf, "u": u_plus_d, "v": v_minus_d, "d": vs, "tagA": vtagA, "tagB": vtagB},
            [p_rot1_tagA, e_ch_disj],
        ),
        doc="Inductive closure: chained counter-rotations `Rot_s(Rot_d(u, v))` remain disjoint from `tagB`.",
        e_hyps=[
            ("thm-cprefix-chain-disjoint.1", rk.eq(ptag_uv, vtagA)),
            ("thm-cprefix-chain-disjoint.2", wn(rk.eq(vtagA, vtagB))),
        ],
    )

    # -----------------------------------------------------------------------
    # 8. Family 4: Circular F_83[i] Complex Rotors & Brahmagupta-Fibonacci Norm
    # -----------------------------------------------------------------------
    b.comment("--- 8. Family 4: Circular F_83[i] Unit-Norm Preservation ---")

    z_u_iv = rk.add(vu, rk.mul(vi, vv))
    z_a_ib = rk.add(va, rk.mul(vi, vb))
    re_part = rk.sub(rk.mul(vu, va), rk.mul(vv, vb))
    im_part = rk.add(rk.mul(vu, vb), rk.mul(vv, va))
    i_sq = rk.mul(vi, vi)
    vb_prod = rk.mul(vv, vb)

    e_isq = b.hyp("thm-f83i-mul-re-im.1", rk.eq(i_sq, rk.neg(rk.c1)))
    # (u + i*v)*(a + i*b) = (u*a + (i*i)*(v*b)) + i*(u*b + v*a) -> substitute i*i = -1
    mid_complex = rk.add(rk.add(rk.mul(vu, va), rk.mul(i_sq, vb_prod)), rk.mul(vi, im_part))
    b.add_theorem(
        "thm-f83i-mul-re-im",
        rk.eq(rk.mul(z_u_iv, z_a_ib), rk.add(re_part, rk.mul(vi, im_part))),
        rk.chain(
            rk.prove_poly_eq(rk.mul(z_u_iv, z_a_ib), mid_complex),
            rk.cong_add_l(rk.cong_add_r(rk.mul(vu, va), rk.cong_mul_l(e_isq, vb_prod)), rk.mul(vi, im_part)),
            rk.prove_poly_eq(
                rk.add(rk.add(rk.mul(vu, va), rk.mul(rk.neg(rk.c1), vb_prod)), rk.mul(vi, im_part)),
                rk.add(re_part, rk.mul(vi, im_part)),
            ),
        ),
        doc="Complex multiplication `(u + i*v)*(a + i*b) = (u*a - v*b) + i*(u*b + v*a)` over `i*i = -1`.",
        e_hyps=[("thm-f83i-mul-re-im.1", rk.eq(i_sq, rk.neg(rk.c1)))],
    )

    norm_prod_lhs = rk.add(rk.sq(re_part), rk.sq(im_part))
    norm_u = rk.add(rk.sq(vu), rk.sq(vv))
    norm_a = rk.add(rk.sq(va), rk.sq(vb))
    b.add_theorem(
        "thm-brahmagupta-fibonacci",
        rk.eq(norm_prod_lhs, rk.mul(norm_u, norm_a)),
        rk.prove_poly_eq(norm_prod_lhs, rk.mul(norm_u, norm_a)),
        doc=(
            "Brahmagupta-Fibonacci Identity: `(u*a - v*b)^2 + (u*b + v*a)^2 = (u^2 + v^2)*(a^2 + b^2)`\n"
            "proved unconditionally from the 9 commutative-ring axioms."
        ),
    )

    e_unit_rotor = b.hyp("thm-f83i-brahmagupta-norm.1", rk.eq(norm_a, rk.c1))
    b.add_theorem(
        "thm-f83i-brahmagupta-norm",
        rk.eq(norm_prod_lhs, norm_u),
        rk.chain(
            b.apply("thm-brahmagupta-fibonacci", {"u": vu, "v": vv, "a": va, "b": vb}),
            rk.cong_mul_r(norm_u, e_unit_rotor),
            b.apply("ax-mul-one", {"a": norm_u}),
        ),
        doc=(
            "RoCAOS Theorem 4 (Circular F_83[i] Unit-Norm Preservation): whenever `a^2 + b^2 = 1`,\n"
            "multiplying `(u + i*v)` by unit rotor `(a + i*b)` preserves norm `(u*a - v*b)^2 + (u*b + v*a)^2 = u^2 + v^2`."
        ),
        e_hyps=[("thm-f83i-brahmagupta-norm.1", rk.eq(norm_a, rk.c1))],
    )

    # -----------------------------------------------------------------------
    # 9. Family 5: Two-Gear `Liquid -> Sealed` Prefix Homomorphism & Telescoping
    # -----------------------------------------------------------------------
    b.comment("--- 9. Family 5: Two-Gear Liquid->Sealed Net-Diff Telescoping ---")

    def sadd(x: Expr, y: Expr) -> Expr:
        return b.syn("syn-sadd", s1=x, s2=y)

    def ssub(x: Expr, y: Expr) -> Expr:
        return b.syn("syn-ssub", s1=x, s2=y)

    def sneg(x: Expr) -> Expr:
        return b.syn("syn-sneg", s1=x)

    def pi(x: Expr) -> Expr:
        return rk.reg(b.syn("syn-pi", s1=x))

    def eqs_trans(p1: Proof, p2: Proof, x: Expr, y: Expr, z: Expr) -> Proof:
        return b.apply("ax-eqs-trans", {"s1": x, "s2": y, "s3": z}, [p1, p2])

    # Prove `pi(0s) = 0`, `pi(negS s1) = - pi(s1)`, and `pi(s1 -s s2) = pi(s1) - pi(s2)`
    # purely from `ax-pi-add: pi(s1 +s s2) = pi(s1) + pi(s2)`!
    pi0 = pi(s0_const)
    p_pi0_dup = rk.chain(
        rk.sym(b.apply("ax-pi-add", {"s1": s0_const, "s2": s0_const})),
        b.apply(
            "ax-pi-cong",
            {"s1": sadd(s0_const, s0_const), "s2": s0_const},
            [b.apply("ax-sadd-zero", {"s1": s0_const})],
        ),
        rk.sym(b.apply("lem-zero-add", {"a": pi0})),
    )
    b.add_theorem(
        "lem-pi-zero",
        rk.eq(pi0, rk.c0),
        b.apply("lem-add-cancel-r", {"a": pi0, "b": pi0, "c": rk.c0}, [p_pi0_dup]),
        doc="Derived zero preservation `pi(0s) = 0` from additive homomorphism `ax-pi-add`.",
    )

    p_pineg_sum = rk.chain(
        b.apply("ax-add-comm", {"a": pi(sneg(vs1)), "b": pi(vs1)}),
        rk.sym(b.apply("ax-pi-add", {"s1": vs1, "s2": sneg(vs1)})),
        b.apply(
            "ax-pi-cong",
            {"s1": sadd(vs1, sneg(vs1)), "s2": s0_const},
            [b.apply("ax-sadd-neg", {"s1": vs1})],
        ),
        b.apply("lem-pi-zero", {}),
    )
    b.add_theorem(
        "lem-pi-neg",
        rk.eq(pi(sneg(vs1)), rk.neg(pi(vs1))),
        b.apply("lem-neg-unique", {"a": pi(sneg(vs1)), "b": pi(vs1)}, [p_pineg_sum]),
        doc="Derived negation commutation `pi(negS s1) = - pi(s1)`.",
    )

    b.add_theorem(
        "thm-pi-sub-hom",
        rk.eq(pi(ssub(vs1, vs2)), rk.sub(pi(vs1), pi(vs2))),
        rk.chain(
            b.apply(
                "ax-pi-cong",
                {"s1": ssub(vs1, vs2), "s2": sadd(vs1, sneg(vs2))},
                [b.apply("df-ssub", {"s1": vs1, "s2": vs2})],
            ),
            b.apply("ax-pi-add", {"s1": vs1, "s2": sneg(vs2)}),
            rk.cong_add_r(pi(vs1), b.apply("lem-pi-neg", {"s1": vs2})),
            rk.sym(b.apply("df-sub", {"a": pi(vs1), "b": pi(vs2)})),
        ),
        doc="Prefix projection `pi: R^1024 -> R^16` commutes with vector subtraction `pi(s1 -s s2) = pi(s1) - pi(s2)`.",
    )

    # Concrete split-pair `[ L_16 , T_1008 ]` realization witness for `pfst`
    pair_ab = b.syn("syn-pair", a=va, b=vb)
    pair_cd = b.syn("syn-pair", a=vc, b=vd)
    b.add_theorem(
        "lem-pfst-sub-hom",
        rk.eq(
            rk.reg(b.syn("syn-pfst", p1=b.syn("syn-psub", p1=pair_ab, p2=pair_cd))),
            rk.sub(
                rk.reg(b.syn("syn-pfst", p1=pair_ab)),
                rk.reg(b.syn("syn-pfst", p1=pair_cd)),
            ),
        ),
        rk.chain(
            b.apply(
                "ax-pfst-cong",
                {
                    "p1": b.syn("syn-psub", p1=pair_ab, p2=pair_cd),
                    "p2": b.syn("syn-pair", a=rk.sub(va, vc), b=rk.sub(vb, vd)),
                },
                [b.apply("df-psub", {"a": va, "b": vb, "c": vc, "d": vd})],
            ),
            b.apply("df-pfst", {"a": rk.sub(va, vc), "b": rk.sub(vb, vd)}),
            rk.cong_sub(
                rk.sym(b.apply("df-pfst", {"a": va, "b": vb})),
                rk.sym(b.apply("df-pfst", {"a": vc, "b": vd})),
            ),
        ),
        doc="Explicit product witness `R^1024 = R^16 x R^1008`: `pfst(<L1,T1> -p <L2,T2>) = pfst(<L1,T1>) - pfst(<L2,T2>)`.",
    )

    # thm-twogear-prefix-telescoping (3-edit session with intermediate churn x0 -> x1 -> x2 -> x3):
    # Under `pi(s0) = l0`, sealing `Solid_1024` once by net surviving diff `s0 +s (x3 -s x0)`
    # satisfies `pi(s0 +s (x3 -s x0)) = (((l0 + (pi(x1) - pi(x0))) + (pi(x2) - pi(x1))) + (pi(x3) - pi(x2)))`.
    e_tg_sync = b.hyp("thm-twogear-prefix-telescoping.1", rk.eq(pi(vs0), vl0))
    liquid_3 = rk.add(
        rk.add(
            rk.add(vl0, rk.sub(pi(vx1), pi(vx0))),
            rk.sub(pi(vx2), pi(vx1)),
        ),
        rk.sub(pi(vx3), pi(vx2)),
    )
    solid_net_3 = sadd(vs0, ssub(vx3, vx0))
    b.add_theorem(
        "thm-twogear-prefix-telescoping",
        rk.eq(pi(solid_net_3), liquid_3),
        rk.chain(
            b.apply("ax-pi-add", {"s1": vs0, "s2": ssub(vx3, vx0)}),
            rk.cong_add(e_tg_sync, b.apply("thm-pi-sub-hom", {"s1": vx3, "s2": vx0})),
            rk.prove_poly_eq(rk.add(vl0, rk.sub(pi(vx3), pi(vx0))), liquid_3),
        ),
        doc=(
            "RoCAOS Theorem 5a (Two-Gear Liquid->Sealed Net-Diff Conservation): under `pi(s0) = l0`,\n"
            "updating `Solid_1024` once on net surviving diff `s0 +s (x3 -s x0)` preserves\n"
            "`pi(Solid_1024) = Liquid_16` across intermediate session edits `x0 -> x1 -> x2 -> x3`."
        ),
        e_hyps=[("thm-twogear-prefix-telescoping.1", rk.eq(pi(vs0), vl0))],
    )

    # thm-twogear-inductive-step (arbitrary m -> m+1 write session induction):
    # Given `pi(s0 +s (xm -s x0)) = lm`, stepping `lm_next = lm + (pi(xn) - pi(xm))`
    # preserves `pi(s0 +s (xn -s x0)) = lm + (pi(xn) - pi(xm))` for arbitrary m >= 0!
    e_ind_m = b.hyp("thm-twogear-inductive-step.1", rk.eq(pi(sadd(vs0, ssub(vxm, vx0))), vlm))
    p_lm_expand = rk.chain(
        rk.sym(e_ind_m),
        b.apply("ax-pi-add", {"s1": vs0, "s2": ssub(vxm, vx0)}),
        rk.cong_add_r(pi(vs0), b.apply("thm-pi-sub-hom", {"s1": vxm, "s2": vx0})),
    )
    b.add_theorem(
        "thm-twogear-inductive-step",
        rk.eq(pi(sadd(vs0, ssub(vxn, vx0))), rk.add(vlm, rk.sub(pi(vxn), pi(vxm)))),
        rk.chain(
            b.apply("ax-pi-add", {"s1": vs0, "s2": ssub(vxn, vx0)}),
            rk.cong_add_r(pi(vs0), b.apply("thm-pi-sub-hom", {"s1": vxn, "s2": vx0})),
            rk.prove_poly_eq(
                rk.add(pi(vs0), rk.sub(pi(vxn), pi(vx0))),
                rk.add(rk.add(pi(vs0), rk.sub(pi(vxm), pi(vx0))), rk.sub(pi(vxn), pi(vxm))),
            ),
            rk.cong_add_l(rk.sym(p_lm_expand), rk.sub(pi(vxn), pi(vxm))),
        ),
        doc=(
            "RoCAOS Theorem 5b (Arbitrary-Length Session Inductive Step): if `pi(s0 +s (xm -s x0)) = lm`\n"
            "after `m` hot-path writes, then after write `m + 1` (`xm -> xn`) net-diff sealing satisfies\n"
            "`pi(s0 +s (xn -s x0)) = lm + (pi(xn) - pi(xm))`."
        ),
        e_hyps=[("thm-twogear-inductive-step.1", rk.eq(pi(sadd(vs0, ssub(vxm, vx0))), vlm))],
    )

    # -----------------------------------------------------------------------
    # 10. Family 6: Fermat-65537 Zero-Bias Reduction, LtHash1024 3-Way Merge,
    #     O(1) Sub-Handle Mount Move Cancellation & Rateless IBLT Conservation
    # -----------------------------------------------------------------------
    b.comment(
        "--- 10. Family 6: Fermat-65537 Zero-Bias Reduction, LtHash1024 3-Way Merge,\n"
        "        O(1) Sub-Handle Mount Re-Prefixing & Rateless IBLT Conservation ---"
    )

    # Theorem 6a (`thm-fermat16-lo-minus-hi`):
    # In F_{65537} where `b = 2^16 = 65536` satisfies `b + 1 = 0`, any 32-bit word `a + b * c`
    # (`a = lo`, `c = hi`) reduces division-freely to `a - c`, and `(b - 1)*(b + 1) = b*b - 1`
    # (`65535 * 65537 = 2^32 - 1`), justifying single-point rejection of `0xFFFFFFFF`.
    e_fermat_b = b.hyp("thm-fermat16-lo-minus-hi.1", rk.eq(rk.add(vb, rk.c1), rk.c0))
    w_limb_word = rk.add(va, rk.mul(vb, vc))
    w_lo_minus_hi = rk.sub(va, vc)
    p_lo_minus_hi = rk.chain(
        rk.prove_poly_eq(w_limb_word, rk.add(w_lo_minus_hi, rk.mul(rk.add(vb, rk.c1), vc))),
        rk.cong_add_r(w_lo_minus_hi, rk.cong_mul_l(e_fermat_b, vc)),
        rk.prove_poly_eq(rk.add(w_lo_minus_hi, rk.mul(rk.c0, vc)), w_lo_minus_hi),
    )
    f_fact_lhs = rk.mul(rk.sub(vb, rk.c1), rk.add(vb, rk.c1))
    f_fact_rhs = rk.sub(rk.mul(vb, vb), rk.c1)
    p_fermat_fact = rk.prove_poly_eq(f_fact_lhs, f_fact_rhs)
    b.add_theorem(
        "thm-fermat16-lo-minus-hi",
        wa(rk.eq(w_limb_word, w_lo_minus_hi), rk.eq(f_fact_lhs, f_fact_rhs)),
        b.apply(
            "ax-and-i",
            {"ph": rk.eq(w_limb_word, w_lo_minus_hi), "ps": rk.eq(f_fact_lhs, f_fact_rhs)},
            [p_lo_minus_hi, p_fermat_fact],
        ),
        doc=(
            "RoCAOS Theorem 6a (Fermat-65537 Zero-Bias Division-Free Limb Reduction): under `b + 1 = 0`\n"
            "(`b = 2^16` in `F_65537`), `a + b*c = a - c` (`lo + 2^16*hi = lo - hi`) and\n"
            "`(b - 1)*(b + 1) = b*b - 1` (`65535 * 65537 = 2^32 - 1`)."
        ),
        e_hyps=[("thm-fermat16-lo-minus-hi.1", rk.eq(rk.add(vb, rk.c1), rk.c0))],
    )

    # Supporting abelian-module (`solid` = F_65537^1024) equational helpers
    def eqs_sym(p: Proof, x: Expr, y: Expr) -> Proof:
        return b.apply("ax-eqs-sym", {"s1": x, "s2": y}, [p])

    def eqs_chain(exprs: list[Expr], proofs: list[Proof]) -> Proof:
        assert len(exprs) == len(proofs) + 1 and len(proofs) >= 1
        acc = proofs[0]
        for idx in range(1, len(proofs)):
            acc = eqs_trans(acc, proofs[idx], exprs[0], exprs[idx], exprs[idx + 1])
        return acc

    def sadd_cong(p1: Proof, x1: Expr, x2: Expr, p2: Proof, y1: Expr, y2: Expr) -> Proof:
        return b.apply("ax-sadd-cong", {"s1": x1, "s2": x2, "x1": y1, "x2": y2}, [p1, p2])

    def sadd_cong_l(p1: Proof, x1: Expr, x2: Expr, y: Expr) -> Proof:
        return sadd_cong(p1, x1, x2, b.apply("ax-eqs-refl", {"s1": y}), y, y)

    def sadd_cong_r(x: Expr, p2: Proof, y1: Expr, y2: Expr) -> Proof:
        return sadd_cong(b.apply("ax-eqs-refl", {"s1": x}), x, x, p2, y1, y2)

    # lem-ssub-cong: s1 =s s2, x1 =s x2 |- (s1 -s x1) =s (s2 -s x2)
    h_ssc1 = b.hyp("lem-ssub-cong.1", weqs(vs1, vs2))
    h_ssc2 = b.hyp("lem-ssub-cong.2", weqs(vx1, vx2))
    b.add_theorem(
        "lem-ssub-cong",
        weqs(ssub(vs1, vx1), ssub(vs2, vx2)),
        eqs_chain(
            [ssub(vs1, vx1), sadd(vs1, sneg(vx1)), sadd(vs2, sneg(vx2)), ssub(vs2, vx2)],
            [
                b.apply("df-ssub", {"s1": vs1, "s2": vx1}),
                sadd_cong(
                    h_ssc1,
                    vs1,
                    vs2,
                    b.apply("ax-sneg-cong", {"s1": vx1, "s2": vx2}, [h_ssc2]),
                    sneg(vx1),
                    sneg(vx2),
                ),
                eqs_sym(b.apply("df-ssub", {"s1": vs2, "s2": vx2}), ssub(vs2, vx2), sadd(vs2, sneg(vx2))),
            ],
        ),
        doc="Subtraction congruence in the `solid` (`F_65537^1024`) module.",
        e_hyps=[("lem-ssub-cong.1", weqs(vs1, vs2)), ("lem-ssub-cong.2", weqs(vx1, vx2))],
    )

    def ssub_cong_l(p1: Proof, x1: Expr, x2: Expr, y: Expr) -> Proof:
        return b.apply(
            "lem-ssub-cong",
            {"s1": x1, "s2": x2, "x1": y, "x2": y},
            [p1, b.apply("ax-eqs-refl", {"s1": y})],
        )

    # lem-sadd-cancel-sub: ((s1 +s s2) -s s2) =s s1
    b.add_theorem(
        "lem-sadd-cancel-sub",
        weqs(ssub(sadd(vs1, vs2), vs2), vs1),
        eqs_chain(
            [
                ssub(sadd(vs1, vs2), vs2),
                sadd(sadd(vs1, vs2), sneg(vs2)),
                sadd(vs1, sadd(vs2, sneg(vs2))),
                sadd(vs1, s0_const),
                vs1,
            ],
            [
                b.apply("df-ssub", {"s1": sadd(vs1, vs2), "s2": vs2}),
                b.apply("ax-sadd-assoc", {"s1": vs1, "s2": vs2, "s3": sneg(vs2)}),
                sadd_cong_r(vs1, b.apply("ax-sadd-neg", {"s1": vs2}), sadd(vs2, sneg(vs2)), s0_const),
                b.apply("ax-sadd-zero", {"s1": vs1}),
            ],
        ),
        doc="Additive cancellation `((s1 +s s2) -s s2) =s s1` in `F_65537^1024`.",
    )

    # lem-ssub-add-cancel: ((s1 -s s2) +s s2) =s s1
    b.add_theorem(
        "lem-ssub-add-cancel",
        weqs(sadd(ssub(vs1, vs2), vs2), vs1),
        eqs_chain(
            [
                sadd(ssub(vs1, vs2), vs2),
                sadd(sadd(vs1, sneg(vs2)), vs2),
                sadd(vs1, sadd(sneg(vs2), vs2)),
                sadd(vs1, sadd(vs2, sneg(vs2))),
                sadd(vs1, s0_const),
                vs1,
            ],
            [
                sadd_cong_l(
                    b.apply("df-ssub", {"s1": vs1, "s2": vs2}),
                    ssub(vs1, vs2),
                    sadd(vs1, sneg(vs2)),
                    vs2,
                ),
                b.apply("ax-sadd-assoc", {"s1": vs1, "s2": sneg(vs2), "s3": vs2}),
                sadd_cong_r(
                    vs1,
                    b.apply("ax-sadd-comm", {"s1": sneg(vs2), "s2": vs2}),
                    sadd(sneg(vs2), vs2),
                    sadd(vs2, sneg(vs2)),
                ),
                sadd_cong_r(vs1, b.apply("ax-sadd-neg", {"s1": vs2}), sadd(vs2, sneg(vs2)), s0_const),
                b.apply("ax-sadd-zero", {"s1": vs1}),
            ],
        ),
        doc="Inverse cancellation `((s1 -s s2) +s s2) =s s1` in `F_65537^1024`.",
    )

    # lem-sadd-right-comm: ((s1 +s s2) +s s3) =s ((s1 +s s3) +s s2)
    b.add_theorem(
        "lem-sadd-right-comm",
        weqs(sadd(sadd(vs1, vs2), vs3), sadd(sadd(vs1, vs3), vs2)),
        eqs_chain(
            [
                sadd(sadd(vs1, vs2), vs3),
                sadd(vs1, sadd(vs2, vs3)),
                sadd(vs1, sadd(vs3, vs2)),
                sadd(sadd(vs1, vs3), vs2),
            ],
            [
                b.apply("ax-sadd-assoc", {"s1": vs1, "s2": vs2, "s3": vs3}),
                sadd_cong_r(
                    vs1,
                    b.apply("ax-sadd-comm", {"s1": vs2, "s2": vs3}),
                    sadd(vs2, vs3),
                    sadd(vs3, vs2),
                ),
                eqs_sym(
                    b.apply("ax-sadd-assoc", {"s1": vs1, "s2": vs3, "s3": vs2}),
                    sadd(sadd(vs1, vs3), vs2),
                    sadd(vs1, sadd(vs3, vs2)),
                ),
            ],
        ),
        doc="Right commutativity `((s1 +s s2) +s s3) =s ((s1 +s s3) +s s2)` in `F_65537^1024`.",
    )

    # Theorem 6b (`thm-lthash-3way-merge-comm`):
    # (1) `(s1 +s (s2 -s s0)) =s (s2 +s (s1 -s s0))`
    # (2) `((s0 +s x1) +s ((s0 +s x2) -s s0)) =s (s0 +s (x1 +s x2))`
    m3_lhs = sadd(vs1, ssub(vs2, vs0))
    m3_rhs = sadd(vs2, ssub(vs1, vs0))
    p_m3_comm = eqs_chain(
        [
            m3_lhs,
            sadd(vs1, sadd(vs2, sneg(vs0))),
            sadd(sadd(vs1, vs2), sneg(vs0)),
            sadd(sadd(vs2, vs1), sneg(vs0)),
            sadd(vs2, sadd(vs1, sneg(vs0))),
            m3_rhs,
        ],
        [
            sadd_cong_r(vs1, b.apply("df-ssub", {"s1": vs2, "s2": vs0}), ssub(vs2, vs0), sadd(vs2, sneg(vs0))),
            eqs_sym(
                b.apply("ax-sadd-assoc", {"s1": vs1, "s2": vs2, "s3": sneg(vs0)}),
                sadd(sadd(vs1, vs2), sneg(vs0)),
                sadd(vs1, sadd(vs2, sneg(vs0))),
            ),
            sadd_cong_l(
                b.apply("ax-sadd-comm", {"s1": vs1, "s2": vs2}),
                sadd(vs1, vs2),
                sadd(vs2, vs1),
                sneg(vs0),
            ),
            b.apply("ax-sadd-assoc", {"s1": vs2, "s2": vs1, "s3": sneg(vs0)}),
            sadd_cong_r(
                vs2,
                eqs_sym(b.apply("df-ssub", {"s1": vs1, "s2": vs0}), ssub(vs1, vs0), sadd(vs1, sneg(vs0))),
                sadd(vs1, sneg(vs0)),
                ssub(vs1, vs0),
            ),
        ],
    )
    m3_disj_lhs = sadd(sadd(vs0, vx1), ssub(sadd(vs0, vx2), vs0))
    m3_disj_rhs = sadd(vs0, sadd(vx1, vx2))
    p_s0_x2_sub_s0 = eqs_chain(
        [ssub(sadd(vs0, vx2), vs0), ssub(sadd(vx2, vs0), vs0), vx2],
        [
            ssub_cong_l(b.apply("ax-sadd-comm", {"s1": vs0, "s2": vx2}), sadd(vs0, vx2), sadd(vx2, vs0), vs0),
            b.apply("lem-sadd-cancel-sub", {"s1": vx2, "s2": vs0}),
        ],
    )
    p_m3_disj = eqs_chain(
        [m3_disj_lhs, sadd(sadd(vs0, vx1), vx2), m3_disj_rhs],
        [
            sadd_cong_r(sadd(vs0, vx1), p_s0_x2_sub_s0, ssub(sadd(vs0, vx2), vs0), vx2),
            b.apply("ax-sadd-assoc", {"s1": vs0, "s2": vx1, "s3": vx2}),
        ],
    )
    b.add_theorem(
        "thm-lthash-3way-merge-comm",
        wa(weqs(m3_lhs, m3_rhs), weqs(m3_disj_lhs, m3_disj_rhs)),
        b.apply(
            "ax-and-i",
            {"ph": weqs(m3_lhs, m3_rhs), "ps": weqs(m3_disj_lhs, m3_disj_rhs)},
            [p_m3_comm, p_m3_disj],
        ),
        doc=(
            "RoCAOS Theorem 6b (O(1) Homomorphic 3-Way LtHash1024 Merge Law): 3-way merge\n"
            "`s1 +s (s2 -s s0)` commutes symmetrically with `s2 +s (s1 -s s0)` and composes\n"
            "disjoint branch deltas `(s0 +s x1) +s ((s0 +s x2) -s s0) =s s0 +s (x1 +s x2)`."
        ),
    )

    # Theorem 6c (`thm-lthash-mount-move-cancel`):
    # (1) `(((s0 +s x1) -s x1) +s x2) =s (s0 +s x2)`
    # (2) `(((((s0 +s x1) -s x1) +s x2) -s x2) +s x1) =s (s0 +s x1)`
    mv1_lhs = sadd(ssub(sadd(vs0, vx1), vx1), vx2)
    mv1_rhs = sadd(vs0, vx2)
    p_mv1 = sadd_cong_l(
        b.apply("lem-sadd-cancel-sub", {"s1": vs0, "s2": vx1}),
        ssub(sadd(vs0, vx1), vx1),
        vs0,
        vx2,
    )
    mv2_lhs = sadd(ssub(mv1_lhs, vx2), vx1)
    mv2_rhs = sadd(vs0, vx1)
    p_mv2 = eqs_chain(
        [mv2_lhs, sadd(ssub(mv1_rhs, vx2), vx1), mv2_rhs],
        [
            sadd_cong_l(ssub_cong_l(p_mv1, mv1_lhs, mv1_rhs, vx2), ssub(mv1_lhs, vx2), ssub(mv1_rhs, vx2), vx1),
            sadd_cong_l(
                b.apply("lem-sadd-cancel-sub", {"s1": vs0, "s2": vx2}),
                ssub(mv1_rhs, vx2),
                vs0,
                vx1,
            ),
        ],
    )
    b.add_theorem(
        "thm-lthash-mount-move-cancel",
        wa(weqs(mv1_lhs, mv1_rhs), weqs(mv2_lhs, mv2_rhs)),
        b.apply(
            "ax-and-i",
            {"ph": weqs(mv1_lhs, mv1_rhs), "ps": weqs(mv2_lhs, mv2_rhs)},
            [p_mv1, p_mv2],
        ),
        doc=(
            "RoCAOS Theorem 6c (O(1) Sub-Handle Mount Re-Prefixing Telescopic Cancellation):\n"
            "moving a mounted sub-handle from prefix `p1` (`x1`) to `p2` (`x2`) replaces `x1` by `x2`\n"
            "with zero residual drift `(((s0 +s x1) -s x1) +s x2) =s (s0 +s x2)` and round-trips exactly."
        ),
    )

    # Theorem 6d (`thm-lthash-iblt-diff-verify`):
    # Under symmetric-difference intersection equality `(s1 -s x1) =s (s2 -s x2)` (`x1` = localOnly,
    # `x2` = remoteOnly), `((s1 +s x2) -s x1) =s s2`.
    e_iblt_common = b.hyp("thm-lthash-iblt-diff-verify.1", weqs(ssub(vs1, vx1), ssub(vs2, vx2)))
    iblt_lhs = ssub(sadd(vs1, vx2), vx1)
    p_iblt = eqs_chain(
        [
            iblt_lhs,
            sadd(sadd(vs1, vx2), sneg(vx1)),
            sadd(sadd(vs1, sneg(vx1)), vx2),
            sadd(ssub(vs1, vx1), vx2),
            sadd(ssub(vs2, vx2), vx2),
            vs2,
        ],
        [
            b.apply("df-ssub", {"s1": sadd(vs1, vx2), "s2": vx1}),
            b.apply("lem-sadd-right-comm", {"s1": vs1, "s2": vx2, "s3": sneg(vx1)}),
            sadd_cong_l(
                eqs_sym(b.apply("df-ssub", {"s1": vs1, "s2": vx1}), ssub(vs1, vx1), sadd(vs1, sneg(vx1))),
                sadd(vs1, sneg(vx1)),
                ssub(vs1, vx1),
                vx2,
            ),
            sadd_cong_l(e_iblt_common, ssub(vs1, vx1), ssub(vs2, vx2), vx2),
            b.apply("lem-ssub-add-cancel", {"s1": vs2, "s2": vx2}),
        ],
    )
    b.add_theorem(
        "thm-lthash-iblt-diff-verify",
        weqs(iblt_lhs, vs2),
        p_iblt,
        doc=(
            "RoCAOS Theorem 6d (Rateless IBLT Symmetric-Difference LtHash1024 Conservation):\n"
            "whenever `(s1 -s x1) =s (s2 -s x2)` (shared workspace core after peeling `localOnly = x1`\n"
            "and `remoteOnly = x2`), `((s1 +s x2) -s x1) =s s2` recovers the exact remote commitment."
        ),
        e_hyps=[("thm-lthash-iblt-diff-verify.1", weqs(ssub(vs1, vx1), ssub(vs2, vx2)))],
    )

    # -----------------------------------------------------------------------
    # 11. Wave 2 engine mechanisms (P11-P14)
    #
    # The `$e` hypotheses of each theorem are its model: the guards of the engine's
    # transition relation.  Nothing here reads or verifies the Nim or Rust sources.
    # Counters live in their own sort `nat` (never in `ring`, where 83 may equal 0).
    # -----------------------------------------------------------------------
    b.comment("--- 11. Wave 2: order on counters, disjunction, propositional rules ---")
    b.add_c("nat", "suc", "0n", "=n", "lt", "\\/")
    qn = [f"q{k}" for k in range(12)]
    b.add_v(*qn)
    q = [b.add_f(f"f-{v}", "wff", v) for v in qn]
    nat_names = ("nj", "nw", "ns", "nn", "nm", "ne", "na", "nd", "nh")
    b.add_v(*nat_names)
    nj, nw, ns, nn, nm, ne, na, nd, nh = [b.add_f(f"f-{v}", "nat", v) for v in nat_names]
    b.add_syntax("syn-wo", "wff", "( ph \\/ ps )")
    b.add_syntax("syn-n0", "nat", "0n")
    b.add_syntax("syn-suc", "nat", "suc nj")
    b.add_syntax("syn-neqw", "wff", "( nj =n nw )")
    b.add_syntax("syn-wlt", "wff", "( nj lt nw )")
    n0 = b.syn("syn-n0")

    def suc(x: Expr) -> Expr:
        return b.syn("syn-suc", nj=x)

    # Structured formulas: an Expr atom, or a tuple ("->" | "/\\" | "\\/" | "~", ...).
    def E(f) -> Expr:
        if isinstance(f, Expr):
            return f
        if f[0] == "~":
            return b.syn("syn-wn", ph=E(f[1]))
        label = {"->": "syn-wi", "/\\": "syn-wa", "\\/": "syn-wo"}[f[0]]
        return b.syn(label, ph=E(f[1]), ps=E(f[2]))

    def Imp(x, y):
        return ("->", x, y)

    def And(x, y, *more):
        return ("/\\", x, And(y, *more) if more else y)

    def Or(x, y):
        return ("\\/", x, y)

    def Not(x):
        return ("~", x)

    def Eqn(x: Expr, y: Expr) -> Expr:
        return b.syn("syn-neqw", nj=x, nw=y)

    def Lt(x: Expr, y: Expr) -> Expr:
        return b.syn("syn-wlt", nj=x, nw=y)

    A, B, C = ph, ps, ch
    b.add_axiom("ax-and-pr", E(Imp(A, Imp(B, And(A, B)))))
    b.add_axiom("ax-or-il", E(Imp(A, Or(A, B))))
    b.add_axiom("ax-or-ir", E(Imp(B, Or(A, B))))
    b.add_axiom("ax-or-e", E(Imp(Imp(A, C), Imp(Imp(B, C), Imp(Or(A, B), C)))))
    # Equality and strict order on counters; the intended model is the natural numbers.
    b.add_axiom("ax-neq-refl", Eqn(nj, nj))
    b.add_axiom("ax-neq-sym", E(Imp(Eqn(nj, nw), Eqn(nw, nj))))
    b.add_axiom("ax-neq-trans", E(Imp(Eqn(nj, nw), Imp(Eqn(nw, ns), Eqn(nj, ns)))))
    b.add_axiom("ax-suc-cong", E(Imp(Eqn(nj, nw), Eqn(suc(nj), suc(nw)))))
    b.add_axiom("ax-lt-irr", E(Not(Lt(nj, nj))))
    b.add_axiom("ax-lt-trans", E(Imp(Lt(nj, nw), Imp(Lt(nw, ns), Lt(nj, ns)))))
    b.add_axiom("ax-lt-cong-l", E(Imp(Eqn(nj, nw), Imp(Lt(nj, ns), Lt(nw, ns)))))
    b.add_axiom("ax-lt-cong-r", E(Imp(Eqn(nw, ns), Imp(Lt(nj, nw), Lt(nj, ns)))))
    b.add_axiom("ax-lt-suc", Lt(nj, suc(nj)))
    b.add_axiom("ax-lt-suc-mono", E(Imp(Lt(nj, nw), Lt(suc(nj), suc(nw)))))
    b.blank()

    class P:
        """A checked proof together with its structured conclusion."""

        def __init__(self, f, pf: Proof) -> None:
            self.f, self.pf = f, pf

    def rule(label: str, concl, hyps=(), **bind) -> P:
        pf = b.apply(label, {k: E(v) for k, v in bind.items()}, [h.pf for h in hyps])
        assert pf.concl.tokens == E(concl).tokens, f"{label}: unexpected conclusion"
        return P(concl, pf)

    def hyp(label: str, f) -> P:
        return P(f, b.hyp(label, E(f)))

    def MP(p: P, imp: P) -> P:
        assert imp.f[0] == "->" and E(imp.f[1]).tokens == E(p.f).tokens, "MP mismatch"
        return rule("ax-mp", imp.f[2], [p, imp], ph=p.f, ps=imp.f[2])

    def SYL(p1: P, p2: P) -> P:
        x, y, z = p1.f[1], p1.f[2], p2.f[2]
        assert E(p2.f[1]).tokens == E(y).tokens, "SYL mismatch"
        return rule("lem-syl", Imp(x, z), [p1, p2], ph=x, ps=y, ch=z)

    def A1(p: P, g) -> P:
        """|- X  =>  |- (g -> X)"""
        return MP(p, rule("ax-1", Imp(p.f, Imp(g, p.f)), ph=p.f, ps=g))

    def theorem(label: str, hyps: list, build, doc: str) -> None:
        es = [(f"{label}.{k}", E(f)) for k, f in enumerate(hyps, 1)]
        qed = build(*[hyp(name, f) for f, (name, _) in zip(hyps, es)])
        b.add_theorem(label, E(qed.f), qed.pf, doc=doc, e_hyps=es)

    # Generic rules.
    def _mpd(h1: P, h2: P) -> P:
        ax2 = rule("ax-2", Imp(h2.f, Imp(h1.f, Imp(A, C))), ph=A, ps=B, ch=C)
        return MP(h1, MP(h2, ax2))

    theorem("lem-mpd", [Imp(A, B), Imp(A, Imp(B, C))], _mpd, "Modus ponens under an antecedent.")

    def MPD(p1: P, p2: P) -> P:
        """(g -> x), (g -> (x -> y))  =>  (g -> y)"""
        g, x, y = p1.f[1], p1.f[2], p2.f[2][2]
        return rule("lem-mpd", Imp(g, y), [p1, p2], ph=g, ps=x, ch=y)

    def _jca(h1: P, h2: P) -> P:
        pr = rule("ax-and-pr", Imp(B, Imp(C, And(B, C))), ph=B, ps=C)
        return MPD(h2, SYL(h1, pr))

    theorem("lem-jca", [Imp(A, B), Imp(A, C)], _jca, "Conjoin two consequents.")

    def JCA(p1: P, *rest: P) -> P:
        if not rest:
            return p1
        p2 = JCA(*rest)
        g = p1.f[1]
        return rule("lem-jca", Imp(g, And(p1.f[2], p2.f[2])), [p1, p2], ph=g, ps=p1.f[2], ch=p2.f[2])

    def _con3(h: P) -> P:
        nna = rule("lem-notnotr", Imp(Not(Not(A)), A), ph=A)
        nnb = rule("lem-notnot1", Imp(B, Not(Not(B))), ph=B)
        mid = SYL(SYL(nna, h), nnb)
        ax3 = rule("ax-3", Imp(mid.f, Imp(Not(B), Not(A))), ph=Not(A), ps=Not(B))
        return MP(mid, ax3)

    theorem("lem-con3", [Imp(A, B)], _con3, "Contraposition.")

    def CON(p: P) -> P:
        """(x -> y)  =>  (~ y -> ~ x)"""
        x, y = p.f[1], p.f[2]
        return rule("lem-con3", Imp(Not(y), Not(x)), [p], ph=x, ps=y)

    def _cases(h1: P, h2: P) -> P:
        nb_b = SYL(CON(h1), h2)  # ~ps -> ps
        t = nb_b.f
        w1 = rule("ax-1", Imp(Not(B), Imp(Not(Not(t)), Not(B))), ph=Not(B), ps=Not(Not(t)))
        w2 = rule("ax-3", Imp(w1.f[2], Imp(B, Not(t))), ph=Not(t), ps=B)
        under = MPD(nb_b, SYL(w1, w2))  # ~ps -> ~t
        back = rule("ax-3", Imp(under.f, Imp(t, B)), ph=B, ps=t)
        return MP(nb_b, MP(under, back))

    theorem("lem-cases", [Imp(A, B), Imp(Not(A), B)], _cases, "Case analysis.")

    def CASES(p1: P, p2: P) -> P:
        return rule("lem-cases", p1.f[2], [p1, p2], ph=p1.f[1], ps=p1.f[2])

    def _refute(h1: P, h2: P) -> P:
        a_nnb = SYL(h1, rule("lem-notnot1", Imp(B, Not(Not(B))), ph=B))
        a_na = SYL(a_nnb, CON(h2))  # ph -> ~ph
        return CASES(a_na, rule("lem-id", Imp(Not(A), Not(A)), ph=Not(A)))

    theorem("lem-refute", [Imp(A, B), Imp(A, Not(B))], _refute, "Reductio ad absurdum.")

    def REFUTE(p1: P, p2: P) -> P:
        g, x = p1.f[1], p1.f[2]
        return rule("lem-refute", Not(g), [p1, p2], ph=g, ps=x)

    def _jao(h1: P, h2: P) -> P:
        ore = rule("ax-or-e", Imp(h1.f, Imp(h2.f, Imp(Or(A, B), C))), ph=A, ps=B, ch=C)
        return MP(h2, MP(h1, ore))

    theorem("lem-jao", [Imp(A, C), Imp(B, C)], _jao, "Disjunction elimination.")

    def JAO(p1: P, p2: P) -> P:
        x, y, z = p1.f[1], p2.f[1], p1.f[2]
        return rule("lem-jao", Imp(Or(x, y), z), [p1, p2], ph=x, ps=y, ch=z)

    def FST(f) -> P:
        return rule("ax-and-el", Imp(f, f[1]), ph=f[1], ps=f[2])

    def SND(f) -> P:
        return rule("ax-and-er", Imp(f, f[2]), ph=f[1], ps=f[2])

    def parts(g) -> list:
        """Projections `(g -> leaf)` for every conjunct of a right-nested conjunction."""
        out = []
        cur = rule("lem-id", Imp(g, g), ph=g)
        while isinstance(cur.f[2], tuple) and cur.f[2][0] == "/\\":
            out.append(SYL(cur, FST(cur.f[2])))
            cur = SYL(cur, SND(cur.f[2]))
        return out + [cur]

    # --- P11: rolling WAL, snapshot install, segment unlink -----------------
    b.comment("--- 12. P11: Rolling WAL / Snapshot Unlink Crash Safety ---")
    # q0 `index.snap` names the new image, q1 an old segment is unlinked, q2 the directory
    # fsync after rename returned, q3 the old recovery base is complete, q4 recovery yields
    # the committed state.
    new, unl, dsync, old, ok = q[0], q[1], q[2], q[3], q[4]

    def p11_recover(g_unl, g_sync, g_old, r_new, r_old):
        nn_nu = SYL(CON(g_sync), CON(g_unl))  # ~new -> ~unl
        here = rule("lem-id", Imp(Not(new), Not(new)), ph=Not(new))
        case_old = SYL(JCA(here, SYL(nn_nu, g_old)), r_old)
        rec = CASES(r_new, case_old)
        safe = SYL(g_unl, g_sync)  # unl -> new
        return rule("ax-and-i", And(rec.f, safe.f), [rec, safe], ph=rec.f, ps=safe.f)

    theorem(
        "thm-wal-crash-recoverable",
        [Imp(unl, dsync), Imp(dsync, new), Imp(Not(unl), old), Imp(new, ok), Imp(And(Not(new), old), ok)],
        p11_recover,
        "P11a: at every cut (any values of new, unl, dsync) recovery succeeds, and an unlinked\n"
        "segment implies the new snapshot is installed. Guards: unlink only after fsync(dir).",
    )

    # q5 segment `nj` is unlinked, q6 recovery reads segment `nj`, q7 it reads it from the new image.
    gone, read, read_new = q[5], q[6], q[7]

    def p11_noref(only_old, after_new, uses_new, above):
        g = And(gone, read)
        u, r = parts(g)
        have_new = SYL(u, after_new)
        rn = SYL(JCA(have_new, r), uses_new)
        return REFUTE(SYL(u, only_old), SYL(rn, above))

    theorem(
        "thm-wal-no-unlinked-ref",
        [Imp(gone, Lt(nj, nw)), Imp(gone, new), Imp(And(new, read), read_new), Imp(read_new, Not(Lt(nj, nw)))],
        p11_noref,
        "P11b: no segment is both unlinked and read by recovery. Unlink takes only j < watermark,\n"
        "and replay from the installed snapshot reads only j >= watermark.",
    )

    def _notg() -> P:
        w1 = rule("ax-1", Imp(Not(A), Imp(Not(B), Not(A))), ph=Not(A), ps=Not(B))
        w2 = rule("ax-3", Imp(w1.f[2], Imp(A, B)), ph=B, ps=A)
        return SYL(w1, w2)

    theorem("lem-notg", [], _notg, "Ex falso: `~ ph -> ( ph -> ps )`.")

    def _syld(h1: P, h2: P) -> P:
        x_yz = SYL(h2, rule("ax-1", Imp(Imp(B, C), Imp(q[9], Imp(B, C))), ph=Imp(B, C), ps=q[9]))
        dist = rule("ax-2", Imp(x_yz.f[2], Imp(Imp(q[9], B), Imp(q[9], C))), ph=q[9], ps=B, ch=C)
        return MPD(h1, SYL(x_yz, dist))

    theorem("lem-syld", [Imp(A, Imp(q[9], B)), Imp(A, Imp(B, C))], _syld, "Syllogism under an antecedent.")

    def _pm201() -> P:
        g = Imp(A, Not(A))
        ident = rule("lem-id", Imp(g, g), ph=g)
        dist = rule("ax-2", Imp(ident.f, Imp(Imp(g, A), Imp(g, Not(A)))), ph=g, ps=A, ch=Not(A))
        pos = SYL(rule("ax-1", Imp(A, Imp(g, A)), ph=A, ps=g), MP(ident, dist))
        neg = rule("ax-1", Imp(Not(A), Imp(g, Not(A))), ph=Not(A), ps=g)
        return CASES(pos, neg)

    theorem("lem-pm201", [], _pm201, "Reductio: `( ph -> ~ ph ) -> ~ ph`.")

    # q0 interior corruption, q1 torn tail, q2 committed unlink to finish, q3 open writes to disk,
    # q4 open returns ROCAOS_ERR_CORRUPTION.
    bad, torn, pending, mutate, refuse = q[0], q[1], q[2], q[3], q[4]

    def p11_refuse(not_torn, not_pending, why, refused):
        def absurd(atom, neg):  # bad -> (atom -> ~ mutate)
            return SYL(neg, rule("lem-notg", Imp(Not(atom), Imp(atom, Not(mutate))), ph=atom, ps=Not(mutate)))

        t, p = absurd(torn, not_torn), absurd(pending, not_pending)
        ore = rule("ax-or-e", Imp(t.f[2], Imp(p.f[2], Imp(Or(torn, pending), Not(mutate)))),
                   ph=torn, ps=pending, ch=Not(mutate))
        either = MPD(p, MPD(t, A1(ore, bad)))  # bad -> ((torn \/ pending) -> ~ mutate)
        chain = rule("lem-syld", Imp(bad, Imp(mutate, Not(mutate))), [A1(why, bad), either],
                     ph=bad, q9=mutate, ps=Or(torn, pending), ch=Not(mutate))
        not_mut = SYL(chain, rule("lem-pm201", Imp(chain.f[2], Not(mutate)), ph=mutate))
        return JCA(refused, not_mut)

    theorem(
        "thm-wal-interior-corrupt-zero-mutation",
        [Imp(bad, Not(torn)), Imp(bad, Not(pending)), Imp(mutate, Or(torn, pending)), Imp(bad, refuse)],
        p11_refuse,
        "P11c: a damaged frame with a valid frame after it is neither a torn tail nor a committed\n"
        "unlink, so open refuses and writes nothing.",
    )

    # --- P12: horizon-bounded commit GC -------------------------------------
    b.comment("--- 13. P12: Horizon-Bounded Commit GC Reachability ---")
    zero_lt = Lt(n0, suc(nh))

    # q0 ref is a live head, q1 its tip commit is marked.
    def p12_base(h_ge1, seed):
        widen = rule("ax-lt-trans", Imp(h_ge1.f, Imp(Lt(nh, suc(nh)), zero_lt)), nj=n0, nw=nh, ns=suc(nh))
        lt_h = rule("ax-lt-suc", Lt(nh, suc(nh)), nj=nh)
        depth0 = MP(lt_h, MP(h_ge1, widen))
        return JCA(seed, A1(depth0, q[0]))

    theorem(
        "thm-horizon-head-base",
        [Lt(n0, nh), Imp(q[0], q[1])],
        p12_base,
        "P12 base case: with H >= 1 the tip of a live head is marked at distance 0 < H + 1.",
    )

    # q0 commit c is marked at distance `nd`, q1 p is a parent of c, q2 p is marked.
    marked_c, edge, marked_p = q[0], q[1], q[2]

    def p12_step(mark):
        g = And(marked_c, edge, Lt(nd, nh))
        _, _, below = parts(g)
        mono = rule("ax-lt-suc-mono", Imp(Lt(nd, nh), Lt(suc(nd), suc(nh))), nj=nd, nw=nh)
        return JCA(mark, SYL(below, mono))

    theorem(
        "thm-horizon-parent-step",
        [Imp(And(marked_c, edge, Lt(nd, nh)), marked_p)],
        p12_step,
        "P12 induction step: a parent of a commit marked at distance d < H is marked, and its\n"
        "distance d + 1 is again < H + 1. With the base case this covers every distance <= H.",
    )

    # Closure of one marked commit: q0 commit, q1 its tree, q2 a subtree or blob entry of the
    # tree, q3 that child marked, q4 a 160000 entry, q5 its target commit, q6 the target's tree.
    mc, mt, e_tb, mb, e_gl, mg, mgt = q[0], q[1], q[2], q[3], q[4], q[5], q[6]

    def p12_closure(c_t, t_b, t_g, g_t, safe_c, safe_t, safe_b, safe_g, safe_gt):
        def step(edge_, rule_):  # commit -> (edge -> child)
            pr = rule("ax-and-pr", Imp(mt, Imp(edge_, And(mt, edge_))), ph=mt, ps=edge_)
            return SYL(c_t, rule("lem-syld", Imp(mt, Imp(edge_, rule_.f[2])), [pr, A1(rule_, mt)],
                                 ph=mt, q9=edge_, ps=And(mt, edge_), ch=rule_.f[2]))

        def then(p, imp):  # (commit -> (edge -> x)), (x -> y)  =>  commit -> (edge -> y)
            x = p.f[2][2]
            return rule("lem-syld", Imp(mc, Imp(p.f[2][1], imp.f[2])), [p, A1(imp, mc)],
                        ph=mc, q9=p.f[2][1], ps=x, ch=imp.f[2])

        blob = then(step(e_tb, t_b), safe_b)
        link = step(e_gl, t_g)
        glc = then(link, safe_g)
        glt = then(then(link, g_t), safe_gt)
        return JCA(SYL(rule("lem-id", Imp(mc, mc), ph=mc), safe_c), SYL(c_t, safe_t), blob, glc, glt)

    keep = q[7:12]  # "not reclaimed" for c, t, b, g, gt
    theorem(
        "thm-horizon-commit-closure",
        [Imp(mc, mt), Imp(And(mt, e_tb), mb), Imp(And(mt, e_gl), mg), Imp(mg, mgt),
         Imp(mc, keep[0]), Imp(mt, keep[1]), Imp(mb, keep[2]), Imp(mg, keep[3]), Imp(mgt, keep[4])],
        p12_closure,
        "P12a: a marked commit keeps itself (q7), its tree (q8), every tree or blob entry (q9),\n"
        "every gitlink target (q10) and that target's tree (q11). Marks imply not reclaimed.\n"
        "Deeper subtrees repeat the entry step.",
    )

    # q0 refs/tags pin, q1 COW mount pin, q2 root marked, q3 reclaimed.
    tag, mount, root, reclaimed = q[0], q[1], q[2], q[3]

    def p12_pin(t_r, m_r, marks):
        ore = rule("ax-or-e", Imp(t_r.f, Imp(m_r.f, Imp(Or(tag, mount), root))), ph=tag, ps=mount, ch=root)
        any_pin = MP(m_r, MP(t_r, ore))
        return SYL(any_pin, marks)

    theorem(
        "thm-horizon-pin-exempt",
        [Imp(tag, root), Imp(mount, root), Imp(root, Not(reclaimed))],
        p12_pin,
        "P12b: a tag-pinned or mount-pinned root is retained. No distance or age appears, so the\n"
        "horizon cannot drop it.",
    )

    # q0 record x retained, q1 x is stored as a delta against y, q2 y retained, q3 y reclaimed,
    # q4 y is a delta against z, q5 z retained, q6 z reclaimed.
    mx, dxy, my, rec_y, dyz, mz, rec_z = q[0], q[1], q[2], q[3], q[4], q[5], q[6]

    def p12_delta(step_y, safe_y, step_z, safe_z):
        g = And(mx, dxy, dyz)
        x, d1, d2 = parts(g)
        have_y = SYL(JCA(x, d1), step_y)
        have_z = SYL(JCA(have_y, d2), step_z)
        return JCA(have_y, SYL(have_y, safe_y), have_z, SYL(have_z, safe_z))

    theorem(
        "thm-horizon-delta-base-chain",
        [Imp(And(mx, dxy), my), Imp(my, Not(rec_y)), Imp(And(my, dyz), mz), Imp(mz, Not(rec_z))],
        p12_delta,
        "P12c: ghost-base edges carry retention along a physical delta chain (two links shown;\n"
        "each further link is the same step), so no base needed for decoding is reclaimed.",
    )

    # --- P13: SACK window, Cornet epoch fence, rotary relay -----------------
    b.comment("--- 14. P13: 64-Frame SACK Window & Cornet Epoch Preemption ---")
    # `ns` frame sequence, `nn` the session's next expected sequence; q0 the frame is applied.
    applies = q[0]
    past = Lt(ns, nn)

    def _com12(h: P) -> P:
        k = rule("ax-1", Imp(B, Imp(A, B)), ph=B, ps=A)
        dist = rule("ax-2", Imp(h.f, Imp(Imp(A, B), Imp(A, C))), ph=A, ps=B, ch=C)
        return SYL(k, MP(h, dist))

    theorem("lem-com12", [Imp(A, Imp(B, C))], _com12, "Swap two antecedents.")

    def not_equal_when_below(x: Expr, y: Expr) -> P:
        """|- ( x lt y -> ~ x =n y )"""
        below, same, yy = Lt(x, y), Eqn(x, y), Lt(y, y)
        cong = rule("ax-lt-cong-l", Imp(same, Imp(below, yy)), nj=x, nw=y, ns=y)
        to_yy = rule("lem-com12", Imp(below, Imp(same, yy)), [cong], ph=same, ps=below, ch=yy)
        irr = rule("ax-lt-irr", Not(yy), nj=y)
        efq = MP(irr, rule("lem-notg", Imp(Not(yy), Imp(yy, Not(same))), ph=yy, ps=Not(same)))
        chain = rule("lem-syld", Imp(below, Imp(same, Not(same))), [to_yy, A1(efq, below)],
                     ph=below, q9=same, ps=yy, ch=Not(same))
        return SYL(chain, rule("lem-pm201", Imp(chain.f[2], Not(same)), ph=same))

    def below_next() -> P:
        """|- ( ( suc s =n n \\/ suc s lt n ) -> s lt n )"""
        s1 = suc(ns)
        step = rule("ax-lt-suc", Lt(ns, s1), nj=ns)
        eq = rule("ax-lt-cong-r", Imp(Eqn(s1, nn), Imp(Lt(ns, s1), past)), nj=ns, nw=s1, ns=nn)
        lt_ = rule("ax-lt-trans", Imp(Lt(ns, s1), Imp(Lt(s1, nn), past)), nj=ns, nw=s1, ns=nn)
        case_eq = MPD(A1(step, Eqn(s1, nn)), eq)
        return JAO(case_eq, MP(step, lt_))

    later = Or(Eqn(suc(ns), nn), Lt(suc(ns), nn))

    def p13_once(guard):
        a_eq = guard  # applies -> s =n nn
        not_eq = SYL(below_next(), not_equal_when_below(ns, nn))  # later -> ~(s =n nn)
        return SYL(not_eq, CON(a_eq))

    theorem(
        "thm-sack-at-most-once",
        [Imp(applies, Eqn(ns, nn))],
        p13_once,
        "P13a: a frame is applied only when its sequence equals `next`. Once `next` is at or past\n"
        "s + 1, no duplicate, retransmission or reordering of s is applied again.",
    )

    # q0 the datagram is applied (next advances), otherwise it is dropped, held or a duplicate.
    moved = Eqn(nm, suc(nn))
    stayed = Eqn(nm, nn)

    def p13_monotone(event):
        s1 = suc(ns)
        inv = later
        goal = Or(Eqn(s1, nm), Lt(s1, nm))
        right = rule("ax-or-ir", Imp(Lt(s1, nm), goal), ph=Eqn(s1, nm), ps=Lt(s1, nm))
        left = rule("ax-or-il", Imp(Eqn(s1, nm), goal), ph=Eqn(s1, nm), ps=Lt(s1, nm))

        # stayed -> (inv -> goal)
        sym = rule("ax-neq-sym", Imp(stayed, Eqn(nn, nm)), nj=nm, nw=nn)
        tr = rule("ax-neq-trans", Imp(Eqn(s1, nn), Imp(Eqn(nn, nm), Eqn(s1, nm))), nj=s1, nw=nn, ns=nm)
        cg = rule("ax-lt-cong-r", Imp(Eqn(nn, nm), Imp(Lt(s1, nn), Lt(s1, nm))), nj=s1, nw=nn, ns=nm)

        def under(h, x, mid, fact, imp):
            """h -> (x -> goal), from h -> mid and mid -> (x -> y) and y -> goal."""
            z = And(h, x)
            hh, xx = parts(z)
            y = imp.f[1]
            m = SYL(hh, fact)
            res = SYL(MPD(xx, SYL(m, mid)), imp)  # (h /\ x) -> goal
            pr = rule("ax-and-pr", Imp(h, Imp(x, z)), ph=h, ps=x)
            return rule("lem-syld", Imp(h, Imp(x, goal)), [pr, A1(res, h)], ph=h, q9=x, ps=z, ch=goal)

        # ( x =n n ) -> ( n =n m -> x =n m ), flipped to take the fact first
        flip_tr = rule("lem-com12", Imp(Eqn(nn, nm), Imp(Eqn(s1, nn), Eqn(s1, nm))), [tr],
                       ph=Eqn(s1, nn), ps=Eqn(nn, nm), ch=Eqn(s1, nm))
        s_eq = under(stayed, Eqn(s1, nn), flip_tr, sym, left)
        s_lt = under(stayed, Lt(s1, nn), cg, sym, right)

        # moved -> (inv -> goal): s + 1 < m in both cases
        step = rule("ax-lt-suc", Lt(nn, suc(nn)), nj=nn)
        msym = rule("ax-neq-sym", Imp(moved, Eqn(suc(nn), nm)), nj=nm, nw=suc(nn))
        to_m = rule("ax-lt-cong-r", Imp(Eqn(suc(nn), nm), Imp(Lt(s1, suc(nn)), Lt(s1, nm))),
                    nj=s1, nw=suc(nn), ns=nm)
        # s + 1 = n  =>  s + 1 < n + 1
        cl = rule("ax-lt-cong-l", Imp(Eqn(nn, s1), Imp(Lt(nn, suc(nn)), Lt(s1, suc(nn)))),
                  nj=nn, nw=s1, ns=suc(nn))
        sy = rule("ax-neq-sym", Imp(Eqn(s1, nn), Eqn(nn, s1)), nj=s1, nw=nn)
        up_eq = MPD(A1(step, Eqn(s1, nn)), SYL(sy, cl))
        tr2 = rule("ax-lt-trans", Imp(Lt(s1, nn), Imp(Lt(nn, suc(nn)), Lt(s1, suc(nn)))),
                   nj=s1, nw=nn, ns=suc(nn))
        up_lt = MPD(A1(step, Lt(s1, nn)), tr2)

        def m_case(x, up):
            z = And(moved, x)
            hh, xx = parts(z)
            fact = SYL(hh, msym)
            res = SYL(MPD(SYL(xx, up), SYL(fact, to_m)), right)
            pr = rule("ax-and-pr", Imp(moved, Imp(x, z)), ph=moved, ps=x)
            return rule("lem-syld", Imp(moved, Imp(x, goal)), [pr, A1(res, moved)],
                        ph=moved, q9=x, ps=z, ch=goal)

        def join(h, p_eq, p_lt):
            ore = rule("ax-or-e", Imp(p_eq.f[2], Imp(p_lt.f[2], Imp(inv, goal))),
                       ph=Eqn(s1, nn), ps=Lt(s1, nn), ch=goal)
            return MPD(p_lt, MPD(p_eq, A1(ore, h)))

        both = JAO(join(stayed, s_eq, s_lt), join(moved, m_case(Eqn(s1, nn), up_eq), m_case(Lt(s1, nn), up_lt)))
        return SYL(event, both)

    theorem(
        "thm-sack-delivery-monotone",
        [Imp(applies, Or(stayed, moved))],
        p13_monotone,
        "P13b induction step: under any datagram event `next` stays or grows by one, so `applied\n"
        "s implies next >= s + 1` is preserved (q0 = an event happened).",
    )

    # `ne` frame epoch, `na` the grant's active epoch; q0 accepted, q1 held in reassembly.
    accept, held = q[0], q[1]

    def p13_stale(commit_guard, held_guard):
        ne_no = not_equal_when_below(ne, na)  # e < a -> ~ e =n a
        no_commit = SYL(ne_no, CON(commit_guard))
        no_held = SYL(ne_no, CON(held_guard))
        later_a = rule("ax-lt-trans", Imp(Lt(ne, na), Imp(Lt(na, suc(na)), Lt(ne, suc(na)))),
                       nj=ne, nw=na, ns=suc(na))
        step = rule("ax-lt-suc", Lt(na, suc(na)), nj=na)
        flip = rule("lem-com12", Imp(Lt(na, suc(na)), Imp(Lt(ne, na), Lt(ne, suc(na)))), [later_a],
                    ph=Lt(ne, na), ps=Lt(na, suc(na)), ch=Lt(ne, suc(na)))
        return JCA(no_commit, no_held, MP(step, flip))

    theorem(
        "thm-cornet-stale-epoch-fenced",
        [Imp(accept, Eqn(ne, na)), Imp(held, Eqn(ne, na))],
        p13_stale,
        "P13c: once the lease epoch passes e (e < active) no frame of epoch e commits or stays in\n"
        "reassembly, and a further preemption keeps it stale. Epochs are unbounded here; the\n"
        "engine's counter is u16, so this assumes fewer than 65,535 re-leases per grant.",
    )

    b.add_theorem(
        "thm-sack-relay-content-invariant",
        rk.eq(rk.add(rk.add(rk.add(vu, vd), vs), rk.sub(rk.sub(vv, vd), vs)), rk.add(vu, vv)),
        rk.prove_poly_eq(
            rk.add(rk.add(rk.add(vu, vd), vs), rk.sub(rk.sub(vv, vd), vs)), rk.add(vu, vv)
        ),
        doc="P13d: two relay hops `(u + d + s, v - d - s)` keep the content sum `u + v` that carries\n"
        "the sequence number and that the ticket MAC covers (any commutative ring, so mod 83).",
    )
    b.blank()

    # --- P14: incremental 128-bucket prefix cache ----------------------------
    # One `solid` value is the whole 128-bucket array of (count, key XOR, hash XOR): any abelian
    # group product is again an abelian group, so the ax-sadd-* axioms apply to it.
    b.comment("--- 15. P14: Incremental IBLT Prefix Cache Equals Full Rebuild ---")
    z = s0_const

    def p14_theorem(label, hyps, goal, build, doc):
        es = [(f"{label}.{k}", h) for k, h in enumerate(hyps, 1)]
        b.add_theorem(label, goal, build(*[b.hyp(n, e) for n, e in es]), doc=doc, e_hyps=es)

    p14_theorem(
        "thm-iblt-insert-step",
        [weqs(vx0, vx1)],
        weqs(sadd(vx0, vs1), sadd(vx1, vs1)),
        lambda h: sadd_cong_l(h, vx0, vx1, vs1),
        "P14 insert step: if the cache x0 equals the rebuild x1, then after `insert(s1)` it equals\n"
        "the rebuild of the larger map.",
    )
    p14_theorem(
        "thm-iblt-erase-step",
        [weqs(vx0, sadd(vx1, vs1))],
        weqs(ssub(vx0, vs1), vx1),
        lambda h: eqs_trans(
            ssub_cong_l(h, vx0, sadd(vx1, vs1), vs1),
            b.apply("lem-sadd-cancel-sub", {"s1": vx1, "s2": vs1}),
            ssub(vx0, vs1), ssub(sadd(vx1, vs1), vs1), vx1,
        ),
        "P14 erase step: if the cache equals the rebuild of a map holding s1 (rest x1), `erase(s1)`\n"
        "yields the rebuild of the rest.",
    )
    p14_theorem(
        "thm-iblt-overwrite-step",
        [weqs(vx0, sadd(vx1, vs1))],
        weqs(sadd(ssub(vx0, vs1), vs2), sadd(vx1, vs2)),
        lambda h: sadd_cong_l(
            b.apply("thm-iblt-erase-step", {"x0": vx0, "x1": vx1, "s1": vs1}, [h]),
            ssub(vx0, vs1), vx1, vs2,
        ),
        "P14 overwrite step: erase the old entry s1 then insert s2.",
    )

    # insert a, b, c then erase b, against the rebuild of {a, c}
    za = sadd(z, vs1)
    zab = sadd(za, vs2)
    zabc = sadd(zab, vs3)
    zac = sadd(za, vs3)
    swap = b.apply("lem-sadd-right-comm", {"s1": za, "s2": vs2, "s3": vs3})  # zabc =s (zac + b)
    b.add_theorem(
        "thm-iblt-trace-equals-rebuild",
        weqs(ssub(zabc, vs2), zac),
        b.apply("thm-iblt-erase-step", {"x0": zabc, "x1": zac, "s1": vs2}, [swap]),
        doc="P14 trace: `insert a; insert b; insert c; erase b` from the empty array is bit-equal to\n"
        "the rebuild of `{a, c}`.",
    )

    base_x, base_y = sadd(vs0, vx1), sadd(vs0, vx2)
    merged = ssub(sadd(vx0, vx3), vs0)
    disj = b.apply("thm-lthash-3way-merge-comm", {"s0": vs0, "s1": vs1, "s2": vs2, "x1": vx1, "x2": vx2})
    law = b.apply(
        "ax-mp",
        {"ph": b.syn("syn-wa", ph=weqs(m3_lhs, m3_rhs), ps=weqs(m3_disj_lhs, m3_disj_rhs)),
         "ps": weqs(m3_disj_lhs, m3_disj_rhs)},
        [disj, b.apply("ax-and-er", {"ph": weqs(m3_lhs, m3_rhs), "ps": weqs(m3_disj_lhs, m3_disj_rhs)})],
    )
    assoc_in = b.apply("ax-sadd-assoc", {"s1": base_x, "s2": base_y, "s3": sneg(vs0)})
    df_in = b.apply("df-ssub", {"s1": sadd(base_x, base_y), "s2": vs0})
    df_y = b.apply("df-ssub", {"s1": base_y, "s2": vs0})
    to_law = eqs_chain(
        [ssub(sadd(base_x, base_y), vs0), sadd(sadd(base_x, base_y), sneg(vs0)),
         sadd(base_x, sadd(base_y, sneg(vs0))), m3_disj_lhs, m3_disj_rhs],
        [df_in, assoc_in,
         sadd_cong_r(base_x, eqs_sym(df_y, ssub(base_y, vs0), sadd(base_y, sneg(vs0))),
                     sadd(base_y, sneg(vs0)), ssub(base_y, vs0)),
         law],
    )

    def p14_merge(h1, h2):
        both = ssub(sadd(base_x, base_y), vs0)
        cong = ssub_cong_l(sadd_cong(h1, vx0, base_x, h2, vx3, base_y),
                           sadd(vx0, vx3), sadd(base_x, base_y), vs0)
        return eqs_trans(cong, to_law, merged, both, m3_disj_rhs)

    p14_theorem(
        "thm-iblt-cached-3way-merge",
        [weqs(vx0, base_x), weqs(vx3, base_y)],
        weqs(merged, m3_disj_rhs),
        p14_merge,
        "P14 merge: `A + B - base` of cached operands (A = base + x1, B = base + x2, disjoint) equals\n"
        "the rebuild `base + (x1 + x2)`.",
    )

    # -----------------------------------------------------------------------
    # 16. Waves 3 and 4 engine mechanisms (P15-P17).  As for P11-P14, the `$e`
    # hypotheses are a hand-written model of the engine's guards.
    # -----------------------------------------------------------------------
    b.comment("--- 16. Waves 3-4: rebuild function on records, helper lemmas ---")
    b.add_c("rec")
    b.add_syntax("syn-rec", "nat", "rec ( nj , nw )")

    def Rec(x: Expr, y: Expr) -> Expr:
        return b.syn("syn-rec", nj=x, nw=y)

    # `rec` is an uninterpreted binary function; only congruence is assumed.
    b.add_axiom(
        "ax-neq-rec-cong",
        E(Imp(Eqn(nj, nm), Imp(Eqn(nw, ne), Eqn(Rec(nj, nw), Rec(nm, ne))))),
    )
    b.blank()

    def EXPORT(g, x, under_both: P) -> P:
        """((g /\\ x) -> z)  =>  (g -> (x -> z))"""
        both, z = And(g, x), under_both.f[2]
        pair = rule("ax-and-pr", Imp(g, Imp(x, both)), ph=g, ps=x)
        return rule("lem-syld", Imp(g, Imp(x, z)), [pair, A1(under_both, g)],
                    ph=g, q9=x, ps=both, ch=z)

    def BOTH(p1: P, p2: P) -> P:
        """|- X , |- Y  =>  |- (X /\\ Y)"""
        pr = rule("ax-and-pr", Imp(p1.f, Imp(p2.f, And(p1.f, p2.f))), ph=p1.f, ps=p2.f)
        return MP(p2, MP(p1, pr))

    def _con2t_direct() -> P:
        # (A -> ~B) -> (B -> ~A): contrapose under the antecedent through `~~A -> A`.
        g = Imp(A, Not(B))
        z = And(g, Not(Not(A)))
        nna = rule("lem-notnotr", Imp(Not(Not(A)), A), ph=A)
        nb = MPD(SYL(SND(z), nna), FST(z))  # z -> ~B
        flip = EXPORT(g, Not(Not(A)), nb)  # g -> (~~A -> ~B)
        ax3 = rule("ax-3", Imp(Imp(Not(Not(A)), Not(B)), Imp(B, Not(A))), ph=Not(A), ps=B)
        return SYL(flip, ax3)

    theorem("lem-con2t", [], _con2t_direct, "Contraposition as a formula: `(A -> ~B) -> (B -> ~A)`.")

    def CON2(x, y) -> P:
        """|- ((x -> ~y) -> (y -> ~x))"""
        return rule("lem-con2t", Imp(Imp(x, Not(y)), Imp(y, Not(x))), ph=x, ps=y)

    def EQT(p1: P, p2: P) -> P:
        """(g -> x =n y), (g -> y =n z)  =>  (g -> x =n z)"""
        lhs, mid = _sides(p1.f[2])
        mid2, rhs = _sides(p2.f[2])
        assert mid.tokens == mid2.tokens, "EQT mismatch"
        tr = rule("ax-neq-trans", Imp(p1.f[2], Imp(p2.f[2], Eqn(lhs, rhs))), nj=lhs, nw=mid, ns=rhs)
        return MPD(p2, SYL(p1, tr))

    def EQS(p: P) -> P:
        """(g -> x =n y)  =>  (g -> y =n x)"""
        x, y = _sides(p.f[2])
        return SYL(p, rule("ax-neq-sym", Imp(p.f[2], Eqn(y, x)), nj=x, nw=y))

    atoms = {e.tokens: e for e in (nj, nw, ns, nn, nm, ne, na, nd, nh)}
    for x_, y_ in ((nj, nw), (nm, ne), (nd, ns), (nh, ns)):
        atoms[Rec(x_, y_).tokens] = Rec(x_, y_)

    def _sides(eqn: Expr) -> tuple[Expr, Expr]:
        toks, depth = eqn.tokens[1:-1], 0
        for i, t in enumerate(toks):
            depth += {"(": 1, ")": -1}.get(t, 0)
            if t == "=n" and depth == 0:
                return atoms[toks[:i]], atoms[toks[i + 1:]]
        raise AssertionError("not a counter equation")

    # --- P15: hot / cold `.ridx` tiers ---------------------------------------
    b.comment("--- 17. P15: TierTable Hot/Cold Split and Pre-Unlink Re-Promotion ---")
    # q0 the key is evicted.  `na` lookup before, `nd` lookup after, `nh` the hot record,
    # `nj` its `.ridx` entry, `nw` its lifecycle class, rec(nj, nw) the cold reconstruction.
    moved = q[0]

    def p15_evict(was_hot, exact, now_cold, untouched):
        case = EQT(EQT(now_cold, exact), EQS(was_hot))  # moved -> nd = na
        return CASES(case, untouched)

    evict_hyps = [
        Imp(moved, Eqn(na, nh)),
        Imp(moved, Eqn(Rec(nj, nw), nh)),
        Imp(moved, Eqn(nd, Rec(nj, nw))),
        Imp(Not(moved), Eqn(nd, na)),
    ]
    theorem(
        "thm-tier-evict-lookup",
        evict_hyps,
        p15_evict,
        "P15a: eviction of clean sealed keys leaves every lookup of (Hot union Cold_ridx) equal.\n"
        "Guards: a key is evicted only if entry and class rebuild its hot record exactly; every\n"
        "other key is untouched.",
    )

    def p15_live(was_hot, exact, now_cold, untouched):
        same = rule("thm-tier-evict-lookup", Eqn(nd, na), [was_hot, exact, now_cold, untouched],
                    q0=moved, na=na, nh=nh, nj=nj, nw=nw, nd=nd)
        before, after = Eqn(na, ns), Eqn(nd, ns)
        fwd = MP(same, rule("ax-neq-trans", Imp(same.f, Imp(before, after)), nj=nd, nw=na, ns=ns))
        sym = MP(same, rule("ax-neq-sym", Imp(same.f, Eqn(na, nd)), nj=nd, nw=na))
        back = MP(sym, rule("ax-neq-trans", Imp(sym.f, Imp(after, before)), nj=na, nw=nd, ns=ns))
        return BOTH(fwd, back)

    theorem(
        "thm-tier-evict-liveness",
        evict_hyps,
        p15_live,
        "P15a liveness: a key has lifecycle result `s` after eviction iff it had it before.",
    )

    def p15_reopen(same_image, accepted, same_class, exact):
        entry = MP(accepted, same_image)  # nm = nj
        cong = rule("ax-neq-rec-cong", Imp(entry.f, Imp(same_class.f, Eqn(Rec(nm, ne), Rec(nj, nw)))),
                    nj=nm, nm=nj, nw=ne, ne=nw)
        same = MP(same_class, MP(entry, cong))
        tr = rule("ax-neq-trans", Imp(same.f, Imp(exact.f, Eqn(Rec(nm, ne), nh))),
                  nj=Rec(nm, ne), nw=Rec(nj, nw), ns=nh)
        return MP(exact, MP(same, tr))

    theorem(
        "thm-tier-cold-reopen",
        [Imp(q[0], Eqn(nm, nj)), q[0], Eqn(ne, nw), Eqn(Rec(nj, nw), nh)],
        p15_reopen,
        "P15a reopen: a 0x80-flagged `index.snap` is accepted (q0) only if the `.ridx` matches its\n"
        "recorded checksum; with the class round trip the cold record is the one evicted.",
    )

    # One crash cut around the unlink of segment j.  q0 j is unlinked, q1 the WAL frame that
    # unlinks j is durable, q2 the `index.snap` on disk omits keys of j, q3 the older snapshot
    # omitted them, q4 the superseding snapshot is durable, q5 the superseding snapshot omits
    # them, q6 the keys of j are back in the hot tables, q7 recovery needs the index of j.
    gone, framed, omits, old_om, renamed, new_om, thawed, need = q[0:8]

    def p15_nodangle(g_frame, g_thaw, g_super, g_hot, g_disk, g_need):
        # no cut has segment j gone and its keys only in its index
        g = And(gone, omits)
        u, om = parts(g)
        fr = SYL(u, g_frame)
        not_new = SYL(SYL(fr, g_thaw), g_hot)  # g -> ~new_om
        stale, fresh = And(old_om, Not(renamed)), And(renamed, new_om)
        z = And(g, stale)
        zg, zs = parts(z)[0], SND(z)
        z_ren = MPD(SYL(zs, FST(stale)), SYL(SYL(zg, fr), g_super))  # z -> renamed
        notg = rule("lem-notg", Imp(Not(renamed), Imp(renamed, new_om)), ph=renamed, ps=new_om)
        case_stale = EXPORT(g, stale, MPD(z_ren, SYL(SYL(zs, SND(stale)), notg)))
        case_fresh = A1(SND(fresh), g)  # g -> (fresh -> new_om)
        either = SYL(om, g_disk)
        ore = rule("ax-or-e", Imp(case_stale.f[2], Imp(case_fresh.f[2], Imp(Or(stale, fresh), new_om))),
                   ph=stale, ps=fresh, ch=new_om)
        has_new = MPD(either, MPD(case_fresh, MPD(case_stale, A1(ore, g))))
        first = REFUTE(has_new, not_new)  # ~(gone /\ omits)

        g2 = And(gone, need)
        u2, nd_ = parts(g2)
        not_om = MP(first, rule("lem-nand", Imp(Not(g), Imp(gone, Not(omits))), ph=gone, ps=omits))
        om_no = MP(not_om, CON2(gone, omits))  # omits -> ~gone
        nf_no = CON(g_frame)  # ~framed -> ~gone
        never = SYL(SYL(nd_, g_need), JAO(om_no, nf_no))  # g2 -> ~gone
        second = REFUTE(u2, never)
        return BOTH(first, second)

    def _nand() -> P:
        # ~(A /\ B) -> (A -> ~B): under z, `~~B` gives B, hence `A /\ B`, against z.
        g = Not(And(A, B))
        z = And(g, A)
        inner, nnb = And(A, B), Not(Not(B))
        w = And(z, nnb)
        zz = FST(w)
        yes = SYL(SND(w), rule("lem-notnotr", Imp(nnb, B), ph=B))
        pair = rule("ax-and-pr", Imp(A, Imp(B, inner)), ph=A, ps=B)
        got = MPD(yes, SYL(SYL(zz, SND(z)), pair))  # w -> (A /\ B)
        ex = rule("lem-notg", Imp(g, Imp(inner, Not(nnb))), ph=inner, ps=Not(nnb))
        nnn = MPD(got, SYL(SYL(zz, FST(z)), ex))  # w -> ~~~B
        under = EXPORT(z, nnb, nnn)  # z -> (~~B -> ~~~B)
        three = SYL(under, rule("lem-pm201", Imp(under.f[2], Not(nnb)), ph=nnb))
        nb = SYL(three, rule("lem-notnotr", Imp(Not(nnb), Not(B)), ph=Not(B)))
        return EXPORT(g, A, nb)

    theorem("lem-nand", [], _nand, "`~ (A /\\ B) -> (A -> ~ B)`.")

    theorem(
        "thm-tier-preunlink-no-dangling",
        [Imp(gone, framed), Imp(framed, thawed), Imp(framed, Imp(old_om, renamed)),
         Imp(thawed, Not(new_om)), Imp(omits, Or(And(old_om, Not(renamed)), And(renamed, new_om))),
         Imp(need, Or(omits, Not(framed)))],
        p15_nodangle,
        "P15b: at every crash cut no unlinked segment has keys that `index.snap` omits, and recovery\n"
        "never needs the index of an unlinked segment. Guards: thaw, then a durable superseding\n"
        "snapshot, then the unlink frame, then unlink.",
    )

    # --- P16: snapshot watermarks, scrub and hot backup ----------------------
    b.comment("--- 18. P16: Snapshot Watermark Isolation, Scrub and Hot Backup ---")
    # `ns` byte position, `nw` pinned watermark, `nh` pinned byte, `nd` the byte after an event.
    # q0 the event is an append, q1 it unlinks, renames or compacts, q2 it writes this byte of
    # the pinned inode.
    app, relink, wrote = q[0], q[1], q[2]
    below = Lt(ns, nw)

    def p16_byte(app_g, relink_g, keep):
        c_app = SYL(app_g, CON2(wrote, below))  # app -> (below -> ~wrote)
        lift = rule("ax-1", Imp(Not(wrote), Imp(below, Not(wrote))), ph=Not(wrote), ps=below)
        safe = JAO(c_app, SYL(relink_g, lift))
        ev = Or(app, relink)
        return rule("lem-syld", Imp(ev, Imp(below, Eqn(nd, nh))), [safe, A1(keep, ev)],
                    ph=ev, q9=below, ps=Not(wrote), ch=Eqn(nd, nh))

    byte_hyps = [Imp(app, Imp(wrote, Not(below))), Imp(relink, Not(wrote)), Imp(Not(wrote), Eqn(nd, nh))]
    theorem(
        "thm-snap-pinned-byte-stable",
        byte_hyps,
        p16_byte,
        "P16a: no writer append, WAL unlink or compaction changes a byte below the watermark of a\n"
        "pinned descriptor. Guards: appends land at or past the watermark; unlink and compaction\n"
        "never write the old inode.",
    )

    # `nn` file length before an event, `nm` after it; q0 the event happened.
    def p16_len(pinned, grows):
        sn, sm = suc(nn), suc(nm)
        goal = Lt(nw, sm)
        same, more = Eqn(nm, nn), Lt(nn, nm)
        flip = rule("ax-neq-sym", Imp(same, Eqn(nn, nm)), nj=nm, nw=nn)
        cong = rule("ax-suc-cong", Imp(Eqn(nn, nm), Eqn(sn, sm)), nj=nn, nw=nm)
        cr = rule("ax-lt-cong-r", Imp(Eqn(sn, sm), Imp(Lt(nw, sn), goal)), nj=nw, nw=sn, ns=sm)
        swap = rule("lem-com12", Imp(pinned.f, Imp(Eqn(sn, sm), goal)), [cr],
                    ph=Eqn(sn, sm), ps=pinned.f, ch=goal)
        c_same = SYL(SYL(flip, cong), MP(pinned, swap))
        mono = rule("ax-lt-suc-mono", Imp(more, Lt(sn, sm)), nj=nn, nw=nm)
        tr = rule("ax-lt-trans", Imp(pinned.f, Imp(Lt(sn, sm), goal)), nj=nw, nw=sn, ns=sm)
        c_more = SYL(mono, MP(pinned, tr))
        return SYL(grows, JAO(c_same, c_more))

    theorem(
        "thm-snap-watermark-step",
        [Lt(nw, suc(nn)), Imp(q[0], Or(Eqn(nm, nn), Lt(nn, nm)))],
        p16_len,
        "P16a induction step: watermark <= length stays true under events that keep or extend the\n"
        "length of an append-only file, so later appends again land past the watermark.",
    )

    def p16_verdict(app_g, relink_g, keep):
        stable = rule("thm-snap-pinned-byte-stable", Imp(Or(app, relink), Imp(below, Eqn(nd, nh))),
                      [app_g, relink_g, keep], q0=app, q1=relink, q2=wrote, ns=ns, nw=nw, nd=nd, nh=nh)
        refl = rule("ax-neq-refl", Eqn(ns, ns), nj=ns)
        cong = rule("ax-neq-rec-cong", Imp(Eqn(nd, nh), Imp(refl.f, Eqn(Rec(nd, ns), Rec(nh, ns)))),
                    nj=nd, nm=nh, nw=ns, ne=ns)
        out = Eqn(Rec(nd, ns), Rec(nh, ns))
        fn = MP(refl, rule("lem-com12", Imp(refl.f, Imp(Eqn(nd, nh), out)), [cong],
                           ph=Eqn(nd, nh), ps=refl.f, ch=out))
        ev = Or(app, relink)
        return rule("lem-syld", Imp(ev, Imp(below, out)), [stable, A1(fn, ev)],
                    ph=ev, q9=below, ps=Eqn(nd, nh), ch=out)

    theorem(
        "thm-snap-scrub-verdict-stable",
        byte_hyps,
        p16_verdict,
        "P16b: any check computed from a byte below the watermark and its position, here\n"
        "rec(byte, position), has the same verdict after concurrent writer events.",
    )

    # q0 cloned by hard link, q1 cloned by copy, q2 a later source operation writes the linked
    # (sealed) inode, q3 one writes the copy.
    def p16_backup(how, sealed_ro, private, keep_l, keep_c):
        link = MPD(sealed_ro, keep_l)
        copy = MPD(private, keep_c)
        return MP(how, JAO(link, copy))

    theorem(
        "thm-snap-backup-clone-stable",
        [Or(q[0], q[1]), Imp(q[0], Not(q[2])), Imp(q[1], Not(q[3])),
         Imp(q[0], Imp(Not(q[2]), Eqn(nd, nh))), Imp(q[1], Imp(Not(q[3]), Eqn(nd, nh)))],
        p16_backup,
        "P16b backup: a cloned byte keeps its value under later source appends and compactions.\n"
        "Guards: a hard-linked sealed file is never written again; a copy is its own inode.",
    )

    # q0 a check covers this byte, q1 the byte was altered, q2 that check fails, q3 the scrub
    # reports a finding, q4 the scrub wrote to the store.
    cov, altered, fails, finding, wrote_s = q[0:5]

    def p16_detects(detect, report, read_only):
        return BOTH(SYL(detect, report), read_only)

    theorem(
        "thm-snap-scrub-detects",
        [Imp(And(cov, below, altered), fails), Imp(fails, finding), Not(wrote_s)],
        p16_detects,
        "P16c: an altered byte below the watermark that a check covers gives a finding, and the\n"
        "scrub writes nothing. Coverage and collision freedom are assumed, not proved: some cells\n"
        "are not covered (docs/FORMAL_WAVE3_4_PROOFS.md).",
    )

    # --- P17: want / have replication and ref compare-and-swap ---------------
    b.comment("--- 19. P17: Want/Have Closure Transfer and Multi-Ref Compare-and-Swap ---")
    # One object x. q0 x in Closure_S(Wants), q1 x in Closure_S(Haves), q2 x is sent,
    # q3 D held x before, q4 D holds x after.
    in_w, in_h, sent, had, has = q[0:5]

    def p17_close(haves_closed, plan_g, receive):
        flip = JAO(rule("ax-or-ir", Imp(sent, Or(had, sent)), ph=had, ps=sent),
                   rule("ax-or-il", Imp(had, Or(had, sent)), ph=had, ps=sent))
        with_h = SYL(haves_closed, rule("ax-or-il", Imp(had, Or(had, sent)), ph=had, ps=sent))
        yes = SYL(with_h, receive)  # in_h -> has
        case_h = SYL(yes, rule("ax-1", Imp(has, Imp(in_w, has)), ph=has, ps=in_w))
        z = And(Not(in_h), in_w)
        nh_, w_ = parts(z)
        both = SYL(JCA(w_, nh_), plan_g)  # z -> (sent \/ had)
        done = SYL(SYL(both, flip), receive)
        case_nh = EXPORT(Not(in_h), in_w, done)
        return CASES(case_h, case_nh)

    theorem(
        "thm-repl-transfer-closes-wants",
        [Imp(in_h, had), Imp(And(in_w, Not(in_h)), Or(sent, had)), Imp(Or(had, sent), has)],
        p17_close,
        "P17a: D ends up holding every object of Closure_S(Wants). Guards: D is closed on Haves; an\n"
        "object outside Closure_S(Haves) is sent unless D already holds it.",
    )

    def p17_noresend(haves_closed, missing_only):
        return SYL(haves_closed, MP(missing_only, CON2(sent, had)))

    theorem(
        "thm-repl-no-resend",
        [Imp(in_h, had), Imp(sent, Not(had))],
        p17_noresend,
        "P17b: no object of Closure_S(Haves) is sent: D holds it and only missing ids are fetched.",
    )

    # Edge x -> y, sent dependencies first.  `nj`, `nw` positions of x, y in the send order,
    # `ns` how many have arrived.  q0 D held x, q1 D held y, q2 x is sent, q3 y is sent,
    # q4 x refers to y.
    dx, dy, sx, sy, edge = q[0:5]

    def p17_prefix(d_closed, order):
        arrived_y = And(sy, Lt(nw, ns))
        goal = Or(dy, arrived_y)
        il = rule("ax-or-il", Imp(dy, goal), ph=dy, ps=arrived_y)
        ir = rule("ax-or-ir", Imp(arrived_y, goal), ph=dy, ps=arrived_y)
        held_old = EXPORT(dx, edge, SYL(d_closed, il))  # dx -> (edge -> goal)
        later = And(sx, Lt(nj, ns))
        g = And(later, edge)
        lat, ed = parts(g)
        sx_ = SYL(lat, FST(later))
        x_in = SYL(lat, SND(later))
        either = SYL(JCA(sx_, ed), order)  # g -> (dy \/ (sy /\ nw < nj))
        dep = And(sy, Lt(nw, nj))
        w = And(g, dep)
        wg, wd = parts(w)[0], SND(w)
        tr = rule("ax-lt-trans", Imp(Lt(nw, nj), Imp(Lt(nj, ns), Lt(nw, ns))), nj=nw, nw=nj, ns=ns)
        y_in = MPD(SYL(wg, x_in), SYL(SYL(wd, SND(dep)), tr))
        case_dep = EXPORT(g, dep, SYL(JCA(SYL(wd, FST(dep)), y_in), ir))
        case_dy = A1(il, g)
        ore = rule("ax-or-e", Imp(case_dy.f[2], Imp(case_dep.f[2], Imp(Or(dy, dep), goal))),
                   ph=dy, ps=dep, ch=goal)
        got = MPD(either, MPD(case_dep, MPD(case_dy, A1(ore, g))))
        held_new = EXPORT(later, edge, got)  # later -> (edge -> goal)
        joined = JAO(held_old, held_new)  # held x -> (edge -> goal)
        held = Or(dx, later)
        z = And(held, edge)
        h_, e_ = parts(z)
        return MPD(e_, SYL(h_, joined))

    theorem(
        "thm-repl-prefix-closed",
        [Imp(And(dx, edge), dy), Imp(And(sx, edge), Or(dy, And(sy, Lt(nw, nj))))],
        p17_prefix,
        "P17a interrupted cycle: after any prefix of the send order, D plus what arrived is closed\n"
        "under every edge. Guards: D was closed; a sent object's children are held or sent earlier.",
    )

    # Two arbitrary refs of the vector: old `nh`, `ne`; new `nw`, `nm`; after `nd`, `na`.
    # q0 every check passes, q1 the changes are applied, q2 one old value or target does not fit.
    checks, applied, misfit = q[0:3]
    all_new = And(Eqn(nd, nw), Eqn(na, nm))
    all_old = And(Eqn(nd, nh), Eqn(na, ne))

    def p17_cas(gate, do_new, keep_old, reject):
        outcome = Or(all_new, all_old)
        yes = SYL(do_new, rule("ax-or-il", Imp(all_new, outcome), ph=all_new, ps=all_old))
        no = SYL(keep_old, rule("ax-or-ir", Imp(all_old, outcome), ph=all_new, ps=all_old))
        refused = SYL(SYL(reject, CON(gate)), keep_old)  # misfit -> all old
        return BOTH(CASES(yes, no), refused)

    theorem(
        "thm-repl-cas-all-or-nothing",
        [Imp(applied, checks), Imp(applied, all_new), Imp(Not(applied), all_old),
         Imp(misfit, Not(checks))],
        p17_cas,
        "P17c: with no crash and no other writer, a ref update installs every new value or none,\n"
        "and one ref that does not fit leaves all unchanged. Guard: all checks precede any write.",
    )

    # One ref at a crash cut: q0 still old, q1 already new, q2 old target closed, q3 new target
    # closed, q4 current target closed.
    def p17_cut(either, old_ok, new_ok, read_old, read_new):
        c_old = MPD(A1(old_ok, q[0]), read_old)
        c_new = MPD(A1(new_ok, q[1]), read_new)
        return MP(either, JAO(c_old, c_new))

    theorem(
        "thm-repl-cas-crash-cut-closed",
        [Or(q[0], q[1]), q[2], q[3], Imp(q[0], Imp(q[2], q[4])), Imp(q[1], Imp(q[3], q[4]))],
        p17_cut,
        "P17c crash cut: the engine writes refs one at a time, so a crash can leave a mix of old and\n"
        "new values; each ref still names a closed object.",
    )

    # -----------------------------------------------------------------------
    # 20. Wave 6.4 (P18-P20).  The `$e` hypotheses are again a hand-written model.
    # -----------------------------------------------------------------------
    b.comment("--- 20. P18: OID-Deduplicated, Barren-Subtree-Cached NFA Search ---")
    b.add_c("plus")
    b.add_syntax("syn-nplus", "nat", "( nj plus nw )")

    def Plus(x: Expr, y: Expr) -> Expr:
        return b.syn("syn-nplus", nj=x, nw=y)

    # The one new axiom: addition of naturals is monotone (`x <= y` is `~ y lt x`).
    b.add_axiom(
        "ax-nplus-mono",
        E(Imp(Not(Lt(nn, nj)), Imp(Not(Lt(nm, nw)), Not(Lt(Plus(nn, nm), Plus(nj, nw)))))),
    )
    b.blank()

    def rec_cong(x1: Expr, x2: Expr, y1: Expr, y2: Expr) -> P:
        """|- (x1 = x2 -> (y1 = y2 -> rec(x1, y1) = rec(x2, y2)))"""
        return rule("ax-neq-rec-cong",
                    Imp(Eqn(x1, x2), Imp(Eqn(y1, y2), Eqn(Rec(x1, y1), Rec(x2, y2)))),
                    nj=x1, nm=x2, nw=y1, ne=y2)

    def tr_f(x: Expr, y: Expr, z: Expr) -> P:
        """|- (x = y -> (y = z -> x = z))"""
        return rule("ax-neq-trans", Imp(Eqn(x, y), Imp(Eqn(y, z), Eqn(x, z))), nj=x, nw=y, ns=z)

    def sym_f(x: Expr, y: Expr) -> P:
        return rule("ax-neq-sym", Imp(Eqn(x, y), Eqn(y, x)), nj=x, nw=y)

    def nrefl(x: Expr) -> P:
        return rule("ax-neq-refl", Eqn(x, x), nj=x)

    def TR(p1: P, p2: P, x: Expr, y: Expr, z: Expr) -> P:
        """(g -> x = y), (g -> y = z)  =>  (g -> x = z)"""
        return MPD(p2, SYL(p1, tr_f(x, y, z)))

    def RC(p1: P, p2: P, x1: Expr, x2: Expr, y1: Expr, y2: Expr) -> P:
        """(g -> x1 = x2), (g -> y1 = y2)  =>  (g -> rec(x1, y1) = rec(x2, y2))"""
        return MPD(p2, SYL(p1, rec_cong(x1, x2, y1, y2)))

    # na uncached result of a file, nd deduplicated result, nj its blob id, nm the cache key,
    # nw the matcher and options.  q0 the cache was hit.
    hit = q[0]

    def p18_memo(spec, same_key, stored, fresh):
        g = hit
        key = RC(same_key, A1(nrefl(nw), g), nm, nj, nw, nw)
        to_spec = TR(stored, key, nd, Rec(nm, nw), Rec(nj, nw))
        flip = MP(spec, sym_f(na, Rec(nj, nw)))  # rec(nj, nw) = na
        yes = TR(to_spec, A1(flip, g), nd, Rec(nj, nw), na)
        no = TR(fresh, A1(flip, Not(g)), nd, Rec(nj, nw), na)
        return CASES(yes, no)

    theorem(
        "thm-grep-blob-memo",
        [Eqn(na, Rec(nj, nw)), Imp(hit, Eqn(nm, nj)), Imp(hit, Eqn(nd, Rec(nm, nw))),
         Imp(Not(hit), Eqn(nd, Rec(nj, nw)))],
        p18_memo,
        "P18a: scanning each distinct blob id once gives every path the lines that scanning it\n"
        "again would. Guards: the matcher is a function of the bytes and the options; equal ids\n"
        "name equal bytes (no collision); the cache holds the result of its key.",
    )

    # q0 the subtree is pruned.  nm the tree recorded barren, nj the tree met now, nw the
    # prefix class at recording ("wholly inside"), ne the class now.
    pruned_ = q[0]

    def p18_barren(same_tree, same_class, recorded):
        key = RC(same_tree, same_class, nm, nj, nw, ne)
        flip = SYL(key, sym_f(Rec(nm, nw), Rec(nj, ne)))
        return TR(flip, recorded, Rec(nj, ne), Rec(nm, nw), n0)

    theorem(
        "thm-grep-barren-prune",
        [Imp(pruned_, Eqn(nm, nj)), Imp(pruned_, Eqn(nw, ne)), Imp(pruned_, Eqn(Rec(nm, nw), n0))],
        p18_barren,
        "P18b: a pruned subtree has no match. Guards: the tree id and the prefix class are those\n"
        "under which it was searched as a whole and found without a match (`0n`).",
    )

    # One entry of the ordered walk.  nm, ne outputs so far (deduplicated, uncached); nj, nw
    # what the entry appends; rec(out, x) is append, not assumed commutative.  q0 pruned.
    def p18_walk(so_far, visited, skip_c, skip_u):
        g = pruned_
        flip = SYL(skip_u, sym_f(nw, n0))
        yes = TR(skip_c, flip, nj, n0, nw)
        entry = CASES(yes, visited)  # nj = nw
        return MP(entry, MP(so_far, rec_cong(nm, ne, nj, nw)))

    theorem(
        "thm-grep-walk-step",
        [Eqn(nm, ne), Imp(Not(pruned_), Eqn(nj, nw)), Imp(pruned_, Eqn(nj, n0)),
         Imp(pruned_, Eqn(nw, n0))],
        p18_walk,
        "P18c induction step: if the outputs agree before an entry they agree after it, in the\n"
        "same order. Guards: both walks take entries in one order; a visited entry appends the\n"
        "same matches; a pruned one appends none here and none uncached (P18b).",
    )

    # na work of k positions, nj its bound, nd work of the next position, nw the program size,
    # nn the bound after k + 1 positions.
    def p18_work(so_far, per_pos, next_bound):
        mono = rule("ax-nplus-mono",
                    Imp(Not(Lt(nj, na)), Imp(Not(Lt(nw, nd)), Not(Lt(Plus(nj, nw), Plus(na, nd))))),
                    nn=nj, nj=na, nm=nw, nw=nd)
        below = MP(per_pos, MP(so_far, mono))  # ~ (nj + nw) lt (na + nd)
        g = Lt(nn, Plus(na, nd))
        cong = rule("ax-lt-cong-l", Imp(Eqn(nn, Plus(nj, nw)), Imp(g, Lt(Plus(nj, nw), Plus(na, nd)))),
                    nj=nn, nw=Plus(nj, nw), ns=Plus(na, nd))
        return MP(below, CON(MP(next_bound, cong)))

    theorem(
        "thm-grep-nfa-work-step",
        [Not(Lt(nj, na)), Not(Lt(nw, nd)), Eqn(nn, Plus(nj, nw))],
        p18_work,
        "P18d induction step: work stays <= positions * |program|. Guard: the `seen` generation\n"
        "mark admits each instruction at most once per position (nd <= nw).",
    )

    b.comment("--- 21. P19: Delta-Base Segment Pinning Under Compaction ---")
    # nm / ne base bytes before / after, na / nd delta bytes before / after, nh the object.
    def p19_delta(base_same, delta_same, built):
        after = MP(delta_same, MP(base_same, rec_cong(ne, nm, nd, na)))
        tr = tr_f(Rec(ne, nd), Rec(nm, na), nh)
        flip = MP(built, sym_f(nh, Rec(nm, na)))
        return MP(flip, MP(after, tr))

    theorem(
        "thm-pin-delta-step",
        [Eqn(ne, nm), Eqn(nd, na), Eqn(nh, Rec(nm, na))],
        p19_delta,
        "P19a induction step along a delta chain: if the base reads the same after compaction and\n"
        "the delta record was copied verbatim, the object is reconstructed unchanged.",
    )

    # q0 replay reads this segment for an ancestor, q1 it was recorded before the step,
    # q2 the step moved the ancestor here, q3 it is recorded after the step.
    needs, was, moved_, now = q[0], q[1], q[2], q[3]

    def p19_move(old_inv, dest, kept):
        return SYL(old_inv, CASES(dest, kept))

    theorem(
        "thm-pin-move-closed",
        [Imp(needs, was), Imp(moved_, Imp(was, now)), Imp(Not(moved_), Imp(was, now))],
        p19_move,
        "P19b: the recorded set stays closed over ancestor segments across a step. Guards, as in\n"
        "the engine (`noteRecordMoved`, on compaction, re-post and replay): a record that leaves a\n"
        "recorded segment has its destination recorded; one that stays stays recorded.",
    )

    # q0 needed, q1 recorded, q2 its segment is gone, q3 a durable superseding snapshot names
    # the new place, q4 replay can read it.
    def p19_read(inv, before_unlink, there, remapped):
        g = needs
        case_gone = SYL(inv, before_unlink)  # needs -> (gone -> superseded)
        z = And(g, q[2])
        g_, gone_ = parts(z)
        yes = EXPORT(g, q[2], SYL(MPD(gone_, SYL(g_, case_gone)), remapped))
        both = And(Not(q[2]), g)
        no = EXPORT(Not(q[2]), g, SYL(parts(both)[0], there))
        swap = rule("lem-com12", Imp(q[2], Imp(g, q[4])), [yes], ph=g, ps=q[2], ch=q[4])
        return CASES(swap, no)

    theorem(
        "thm-pin-replay-readable",
        [Imp(needs, was), Imp(was, Imp(q[2], q[3])), Imp(Not(q[2]), q[4]), Imp(q[3], q[4])],
        p19_read,
        "P19c: replay can read every ancestor of an omitted live or tombstoned record. Guards:\n"
        "the segment is recorded; a recorded segment is unlinked only after a durable snapshot\n"
        "that supersedes its location.",
    )

    b.comment("--- 22. P20: Path-Spine Log Filtering and Horizon-Floor Blame ---")
    # nm, ne subtree ids, nw the remaining path, na, nd the entries found below them.
    def p20_subtree(same, left, right):
        down = MP(nrefl(nw), MP(same, rec_cong(nm, ne, nw, nw)))
        a = MP(down, MP(left, tr_f(na, Rec(nm, nw), Rec(ne, nw))))
        flip = MP(right, sym_f(nd, Rec(ne, nw)))
        return MP(flip, MP(a, tr_f(na, Rec(ne, nw), nd)))

    theorem(
        "thm-spine-subtree-equal",
        [Eqn(nm, ne), Eqn(na, Rec(nm, nw)), Eqn(nd, Rec(ne, nw))],
        p20_subtree,
        "P20a: equal subtree ids on the spine give equal entries at the path, so the walk may stop\n"
        "there. Sibling subtrees occur in no hypothesis: they are not read.",
    )

    # na, nd spine entries of commit and first parent; nm, ne those of a full expansion.
    listed_ = q[0]

    def p20_iff(at_c, at_p, only_if, if_):
        full, spine = Eqn(nm, ne), Eqn(na, nd)
        # spine -> full
        s1 = MP(at_c, sym_f(na, nm))  # nm = na
        x = A1(s1, spine)
        y = rule("lem-id", Imp(spine, spine), ph=spine)
        xy = TR(x, y, nm, na, nd)
        s2f = TR(xy, A1(at_p, spine), nm, nd, ne)
        # full -> spine
        u = rule("lem-id", Imp(full, full), ph=full)
        au = TR(A1(at_c, full), u, na, nm, ne)
        flip = MP(at_p, sym_f(nd, ne))
        f2s = TR(au, A1(flip, full), na, ne, nd)
        fwd = SYL(only_if, CON(f2s))
        back = SYL(CON(s2f), if_)
        return BOTH(fwd, back)

    theorem(
        "thm-spine-modifies-iff",
        [Eqn(na, nm), Eqn(nd, ne), Imp(listed_, Not(Eqn(na, nd))), Imp(Not(Eqn(na, nd)), listed_)],
        p20_iff,
        "P20b: a commit is listed iff the path's (mode, id), absent included, differs from its\n"
        "first parent's in the fully expanded trees. Guard: the spine lookup equals that lookup.",
    )

    # q0 a step to the first parent is taken, q1 the commit is a root, q2 the parent is present,
    # q3 the commit is at the horizon floor.  nn child height, nm parent height, nh start bound.
    step_, root_, present_, floor_ = q[0], q[1], q[2], q[3]

    def p20_walk(bounded, down, not_root, need_parent, floor_absent):
        tr = rule("ax-lt-trans", Imp(Lt(nm, nn), Imp(Lt(nn, nh), Lt(nm, nh))), nj=nm, nw=nn, ns=nh)
        keep = MPD(A1(bounded, step_), SYL(down, tr))
        no_root = MP(not_root, CON2(step_, root_))
        nofloor = SYL(floor_absent, CON(need_parent))
        stops = JAO(no_root, nofloor)
        return BOTH(keep, stops)

    theorem(
        "thm-spine-walk-descends",
        [Lt(nn, nh), Imp(step_, Lt(nm, nn)), Imp(step_, Not(root_)), Imp(step_, present_),
         Imp(floor_, Not(present_))],
        p20_walk,
        "P20c: each first-parent step strictly lowers the height, staying below the start bound,\n"
        "and no step leaves a root or a horizon floor. Guard: commit graphs are acyclic.",
    )

    # nh the blamed line, nj the line held at the current commit, nw at the parent.  q0 carried.
    def p20_carry(holds, same):
        g = q[0]
        return TR(same, A1(holds, g), nw, nj, nh)

    theorem(
        "thm-blame-line-carried",
        [Eqn(nj, nh), Imp(q[0], Eqn(nw, nj))],
        p20_carry,
        "P20d induction step: a line passed to the parent is byte-equal to the blamed line.\n"
        "Guard: the line diff maps only equal lines.",
    )

    # q0 carried, q1 root, q2 parent present, q3 floor, q4 attributed here, q5 marked boundary.
    def p20_floor(need_parent, root_stops, floor_absent, here, mark):
        nofloor = SYL(floor_absent, CON(need_parent))
        stops = JAO(root_stops, nofloor)  # (root \/ floor) -> ~carried
        attributed = SYL(stops, here)
        return BOTH(attributed, mark)

    theorem(
        "thm-blame-floor-attributes",
        [Imp(q[0], q[2]), Imp(q[1], Not(q[0])), Imp(q[3], Not(q[2])), Imp(Not(q[0]), q[4]),
         Imp(q[3], q[5])],
        p20_floor,
        "P20e: at a root or horizon floor the line is attributed to that commit, and a floor is\n"
        "marked `boundary` (attribution is a bound, not the introducing commit).",
    )

    out = "\n".join(b.lines) + "\n"
    for ch_code in out.encode("utf-8"):
        assert ch_code in (0x0A, 0x20) or (0x21 <= ch_code <= 0x7E), f"Non-ASCII byte {ch_code:#x}"
    return out


# ---------------------------------------------------------------------------
# 4. Independent Strict Python RPN Metamath Verifier & M1 TheoremCard Sealer
# ---------------------------------------------------------------------------


class MMVerifyError(ValueError):
    pass


@dataclasses.dataclass(frozen=True)
class TheoremCard:
    label: str
    category: str
    local_syms: tuple[str, ...]
    mand_f: tuple[tuple[str, str], ...]
    mand_d: frozenset[tuple[str, str]]
    mand_e: tuple[tuple[str, ...], ...]
    concl: tuple[str, ...]
    body_step_count: int
    proof_sha256: str
    sealed_body_hash: str
    card_hash: str
    mand_hyps: tuple[tuple[str, tuple[str, ...]], ...] = ()

    @property
    def iface_token_len(self) -> int:
        return (
            2 * len(self.mand_f)
            + 2 * len(self.mand_d)
            + sum(len(e) for e in self.mand_e)
            + len(self.concl)
        )


@dataclasses.dataclass
class _ScopeFrame:
    vars: set[str] = dataclasses.field(default_factory=set)
    hyps: list[tuple[str, str, tuple[str, ...]]] = dataclasses.field(default_factory=list)
    d_pairs: set[tuple[str, str]] = dataclasses.field(default_factory=set)


class IndependentMMVerifier:
    """Standalone strict RPN Metamath proof checker and `caos.env.v1` TheoremCard mint."""

    _COMMENT_RE = re.compile(r"\$\((?:(?!\$\(|\$\)).)*?\$\)", flags=re.S)
    _PRINTABLE_RE = re.compile(r"^[\x21-\x7e]+$")

    def __init__(self) -> None:
        self.consts: set[str] = set()
        self.all_vars: set[str] = set()
        self.seen_labels: set[str] = set()
        self.frames: list[_ScopeFrame] = [_ScopeFrame()]
        self.labels: dict[str, tuple[str, object]] = {}
        self._templates: dict[str, tuple] = {}

    def _active_vars(self) -> set[str]:
        return set().union(*(f.vars for f in self.frames))

    def _active_hyps(self) -> list[tuple[str, str, tuple[str, ...]]]:
        return [h for f in self.frames for h in f.hyps]

    def _active_f(self) -> list[tuple[str, str, str]]:
        return [(lbl, hs[0], hs[1]) for hk, lbl, hs in self._active_hyps() if hk == "$f"]

    def _active_e(self) -> list[tuple[str, tuple[str, ...]]]:
        return [(lbl, hs) for hk, lbl, hs in self._active_hyps() if hk == "$e"]

    def _active_d(self) -> set[tuple[str, str]]:
        return set().union(*(f.d_pairs for f in self.frames))

    @staticmethod
    def _caos_digest(tag: str, payload: bytes) -> str:
        header = tag.encode("ascii") + b"\x00" + len(payload).to_bytes(8, "big")
        return hashlib.sha256(header + payload).hexdigest()

    def _check_stmt(self, lbl: str, kw: str, stmt: tuple[str, ...]) -> None:
        if not stmt or stmt[0] not in self.consts:
            raise MMVerifyError(f"Malformed {kw} {lbl}: leading token must be $c")
        typed_vars = {v for _, _, v in self._active_f()}
        for tok in stmt[1:]:
            if tok not in self.consts and tok not in typed_vars:
                raise MMVerifyError(f"Untyped or undeclared token {tok!r} in {kw} {lbl}")

    def verify(self, src: str) -> list[TheoremCard]:
        cleaned = self._COMMENT_RE.sub(" ", src)
        if "$(" in cleaned or "$)" in cleaned:
            raise MMVerifyError("Unclosed or nested Metamath comment")
        tokens = cleaned.split()
        for tok in tokens:
            if not self._PRINTABLE_RE.match(tok):
                raise MMVerifyError(f"Non-printable-ASCII token {tok!r}")

        minted: list[TheoremCard] = []
        i, n = 0, len(tokens)
        while i < n:
            tok = tokens[i]
            if tok == "${":
                self.frames.append(_ScopeFrame())
                i += 1
            elif tok == "$}":
                if len(self.frames) <= 1:
                    raise MMVerifyError("Unmatched $}")
                top = self.frames.pop()
                for _, lbl, _ in top.hyps:
                    self.labels.pop(lbl, None)
                i += 1
            elif tok in ("$c", "$v", "$d"):
                end = tokens.index("$.", i + 1)
                body = tokens[i + 1 : end]
                if tok == "$c":
                    if len(self.frames) != 1:
                        raise MMVerifyError("$c must be top-level")
                    for s in body:
                        if s in (self.consts | self.all_vars | self.seen_labels):
                            raise MMVerifyError(f"Duplicate $c {s}")
                        self.consts.add(s)
                elif tok == "$v":
                    av = self._active_vars()
                    for s in body:
                        if s in (self.consts | av | self.seen_labels):
                            raise MMVerifyError(f"Duplicate $v {s}")
                        self.frames[-1].vars.add(s)
                        self.all_vars.add(s)
                        av.add(s)
                else:
                    raise MMVerifyError("Unexpected $d")
                i = end + 1
            else:
                lbl = tok
                kw = tokens[i + 1]
                if lbl in (self.seen_labels | self.consts | self.all_vars):
                    raise MMVerifyError(f"Duplicate label {lbl}")
                if kw == "$f":
                    end = tokens.index("$.", i + 2)
                    body = tokens[i + 2 : end]
                    typed_vars = {v for _, _, v in self._active_f()}
                    if (
                        len(body) != 2
                        or body[0] not in self.consts
                        or body[1] not in self._active_vars()
                        or body[1] in typed_vars
                    ):
                        raise MMVerifyError(f"Invalid $f {lbl}")
                    entry = (lbl, body[0], body[1])
                    self.frames[-1].hyps.append(("$f", lbl, (body[0], body[1])))
                    self.labels[lbl] = ("$f", entry)
                    self.seen_labels.add(lbl)
                    i = end + 1
                elif kw == "$e":
                    end = tokens.index("$.", i + 2)
                    stmt = tuple(tokens[i + 2 : end])
                    self._check_stmt(lbl, "$e", stmt)
                    self.frames[-1].hyps.append(("$e", lbl, stmt))
                    self.labels[lbl] = ("$e", (lbl, stmt))
                    self.seen_labels.add(lbl)
                    i = end + 1
                elif kw in ("$a", "$p"):
                    if kw == "$a":
                        end = tokens.index("$.", i + 2)
                        stmt = tuple(tokens[i + 2 : end])
                        proof: list[str] = []
                    else:
                        eq_pos = tokens.index("$=", i + 2)
                        end = tokens.index("$.", eq_pos + 1)
                        stmt = tuple(tokens[i + 2 : eq_pos])
                        proof = tokens[eq_pos + 1 : end]
                        if "?" in proof:
                            raise MMVerifyError(f"Placeholder '?' found in {lbl}")

                    self._check_stmt(lbl, kw, stmt)
                    av = self._active_vars()
                    used_vars = {t for t in stmt[1:] if t in av}
                    for _, estmt in self._active_e():
                        used_vars.update(t for t in estmt[1:] if t in av)

                    mand_hyps = tuple(
                        (hk, hs)
                        for hk, _, hs in self._active_hyps()
                        if hk == "$e" or hs[1] in used_vars
                    )
                    mand_f = tuple((hs[0], hs[1]) for hk, hs in mand_hyps if hk == "$f")
                    if {v for _, v in mand_f} != used_vars:
                        raise MMVerifyError(f"Unbound var in {lbl}")
                    mand_d = frozenset(
                        (u, v) for (u, v) in self._active_d() if u in used_vars and v in used_vars
                    )
                    mand_e = tuple(hs for hk, hs in mand_hyps if hk == "$e")
                    syms = tuple(sorted(set(stmt) | {t for e in mand_e for t in e}))
                    body_bytes = " ".join(proof).encode("ascii")
                    proof_sha256 = hashlib.sha256(body_bytes).hexdigest()
                    body_hash = self._caos_digest("caos.blob.v1", body_bytes)
                    iface_repr = repr((syms, mand_f, sorted(mand_d), mand_e, stmt, body_hash)).encode(
                        "ascii"
                    )
                    card_hash = self._caos_digest("caos.env.v1", iface_repr)
                    cat = "core_theorem" if lbl in CORE_THEOREM_LABELS else "supporting_lemma"
                    card = TheoremCard(
                        label=lbl,
                        category=cat,
                        local_syms=syms,
                        mand_f=mand_f,
                        mand_d=mand_d,
                        mand_e=mand_e,
                        concl=stmt,
                        body_step_count=len(proof),
                        proof_sha256=proof_sha256,
                        sealed_body_hash=body_hash,
                        card_hash=card_hash,
                        mand_hyps=mand_hyps,
                    )
                    if kw == "$p":
                        self._verify_rpn(card, proof)
                        minted.append(card)
                    self.labels[lbl] = (kw, card)
                    self.seen_labels.add(lbl)
                    i = end + 1
                else:
                    raise MMVerifyError(f"Unexpected keyword {kw!r}")
        if len(self.frames) != 1:
            raise MMVerifyError("Unclosed ${ at EOF")
        return minted

    def _compiled(self, card: TheoremCard):
        """Per-card substitution templates. Symbols hold no whitespace, so two token tuples are
        equal exactly when their space-joined strings are."""
        got = self._templates.get(card.label)
        if got is None:
            fvars = {v for _, v in card.mand_f}

            def template(stmt: tuple[str, ...]):
                fmt = " ".join("%s" if s in fvars else s.replace("%", "%%") for s in stmt[1:])
                return stmt[0], fmt, tuple(s for s in stmt[1:] if s in fvars)

            hyps = tuple(
                (True, hs[0], hs[1]) if hk == "$f" else (False, *template(hs))
                for hk, hs in card.mand_hyps
            )
            got = self._templates[card.label] = (hyps, template(card.concl))
        return got

    def _verify_rpn(self, target: TheoremCard, proof: list[str]) -> None:
        stack: list[tuple[str, str]] = []
        labels = self.labels
        for step in proof:
            if step not in labels:
                raise MMVerifyError(f"Unknown label {step!r} in {target.label}")
            kind, obj = labels[step]
            if kind == "$f":
                stack.append((obj[1], obj[2]))
            elif kind == "$e":
                estmt = obj[1]
                if estmt not in target.mand_e:
                    raise MMVerifyError(f"Out-of-scope $e {step!r} in {target.label}")
                stack.append((estmt[0], " ".join(estmt[1:])))
            else:
                hyps, (ctc, cfmt, cvars) = self._compiled(obj)
                base = len(stack) - len(hyps)
                if base < 0:
                    raise MMVerifyError(f"Stack underflow at {step!r} in {target.label}")
                subst: dict[str, str] = {}
                for j, hyp in enumerate(hyps):
                    if hyp[0]:
                        entry = stack[base + j]
                        if entry[0] != hyp[1]:
                            raise MMVerifyError(
                                f"Type mismatch at {step!r} in {target.label}: {entry[0]} != {hyp[1]}"
                            )
                        subst[hyp[2]] = entry[1]
                for j, hyp in enumerate(hyps):
                    if not hyp[0]:
                        _, tc, fmt, fv = hyp
                        expected = (tc, fmt % tuple(map(subst.__getitem__, fv)))
                        if stack[base + j] != expected:
                            raise MMVerifyError(
                                f"$e mismatch at {step!r} in {target.label}: "
                                f"{stack[base + j]} != {expected}"
                            )
                del stack[base:]
                stack.append((ctc, cfmt % tuple(map(subst.__getitem__, cvars))))
        want = (target.concl[0], " ".join(target.concl[1:]))
        if len(stack) != 1 or stack[0] != want:
            raise MMVerifyError(f"QED stack mismatch in {target.label}: {stack} != {[want]}")


# ---------------------------------------------------------------------------
# 5. Finite-Model Exhaustive / Stratified Verification (F_83, F_83[i], F_65537)
# ---------------------------------------------------------------------------


def verify_finite_models() -> dict[str, object]:
    t0 = time.perf_counter()
    p83 = 83
    inv2_83 = 42
    assert (2 * inv2_83) % p83 == 1

    # 1. Exhaustive F_83 rotary bijection over all 83^2 = 6,889 pairs
    for c in range(p83):
        for th in range(p83):
            u = (inv2_83 * (c + th)) % p83
            v = (inv2_83 * (c - th)) % p83
            assert (u + v) % p83 == c
            assert (u - v) % p83 == th
    for u in range(p83):
        for v in range(p83):
            c = (u + v) % p83
            th = (u - v) % p83
            assert (inv2_83 * (c + th)) % p83 == u
            assert (inv2_83 * (c - th)) % p83 == v

    # 2. Exhaustive F_83^3 (571,787 triples) counter-rotation & 7-mode c-prefix non-impersonation
    # Mode-family partition of c in 0..82 into 7 disjoint prefix families (`c // 12` -> 0..6):
    for u in range(p83):
        for v in range(p83):
            c_orig = (u + v) % p83
            th_orig = (u - v) % p83
            tag_orig = c_orig // 12
            for s in range(p83):
                d = (inv2_83 * s) % p83
                u2 = (u + d) % p83
                v2 = (v - d) % p83
                assert (u2 + v2) % p83 == c_orig
                assert (u2 - v2) % p83 == (th_orig + s) % p83
                assert ((u2 + v2) % p83) // 12 == tag_orig

    # 3. Exhaustive F_83[i] unit-circle check (84 unit rotors x 6,889 elements = 578,676 products)
    # Because 83 == 3 (mod 4), -1 is non-square in F_83, N(u + i*v) == 0 iff u == v == 0,
    # and N(a + i*b) = a^2 + b^2 == 1 (mod 83) has exactly 83 + 1 = 84 unit rotors!
    assert all((y * y) % p83 != p83 - 1 for y in range(p83)), "-1 must be non-square mod 83"
    assert all(
        (((u * u + v * v) % p83 == 0) == (u == 0 and v == 0))
        for u in range(p83)
        for v in range(p83)
    ), "Anisotropic Gaussian norm on F_83[i] must vanish iff u = v = 0"
    # Closed-form hypergeometric Merkle multi-opening check (Table 1.1 in BRAM_HANDBACK.md)
    import math as _math
    def _merkle_expected_siblings(h: int, q: int) -> float:
        n = 1 << h
        total = _math.comb(n, q)
        active = sum(
            (1 << lvl) * (1.0 - _math.comb(n - (1 << (h - lvl)), q) / total)
            for lvl in range(h)
        )
        return 1.0 + active - q
    assert abs(_merkle_expected_siblings(12, 1) - 12.00) < 1e-9
    assert abs(_merkle_expected_siblings(12, 16) - 114.74) < 0.01
    assert abs(_merkle_expected_siblings(12, 32) - 197.18) < 0.01
    assert abs(_merkle_expected_siblings(12, 64) - 331.08) < 0.01
    unit_rotors = [
        (a, b) for a in range(p83) for b in range(p83) if (a * a + b * b) % p83 == 1
    ]
    assert len(unit_rotors) == 84, f"Expected 84 unit rotors in F_83[i], got {len(unit_rotors)}"
    for a, b in unit_rotors:
        for u in range(p83):
            for v in range(p83):
                re_p = (u * a - v * b) % p83
                im_p = (u * b + v * a) % p83
                assert (re_p * re_p + im_p * im_p) % p83 == (u * u + v * v) % p83

    # 4. Exhaustive 1D F_65537 (`F_4 = 65537`, `inv2 = 32769`) odd `(2x + b)` invertibility +
    #    stratified 256 x 256 = 65,536 rotary grid + Two-Gear R^1024 -> R^16 telescoping check
    p_f4 = 65537
    inv2_f4 = 32769
    assert (2 * inv2_f4) % p_f4 == 1
    for x in range(p_f4):
        for bit in (0, 1):
            step = (2 * x + bit) % p_f4
            assert (inv2_f4 * (step - bit)) % p_f4 == x

    stride = 257  # 257 * 255 = 65535 -> sweeps full F_65537 range cleanly without bias
    grid_pts = [(k * stride) % p_f4 for k in range(256)]
    for c in grid_pts:
        for th in grid_pts:
            u = (inv2_f4 * (c + th)) % p_f4
            v = (inv2_f4 * (c - th)) % p_f4
            assert (u + v) % p_f4 == c
            assert (u - v) % p_f4 == th

    # Two-Gear `Liquid_16` vs `Solid_1024` net-diff telescoping across 8 intermediate churn states
    # (including overwrites and add-then-delete cancellations) over F_65537^1024 and F_65521^1024
    for mod_m in (65521, 65537):
        s0 = [(37 * j + 19) % mod_m for j in range(1024)]
        l_cur = s0[:16]
        # Construct 8 workspace states x_0 .. x_7 where x_2, x_4 are overwritten/reverted before x_7
        states = [
            [((k + 1) * 131 * (j + 3) + 17 * k * k) % mod_m for j in range(1024)]
            for k in range(8)
        ]
        for k in range(1, 8):
            l_cur = [
                (l_cur[j] + (states[k][j] - states[k - 1][j])) % mod_m
                for j in range(16)
            ]
        # Seal Solid_1024 strictly once using only net surviving diff `(states[7] - states[0])`
        s_sealed = [(s0[j] + (states[7][j] - states[0][j])) % mod_m for j in range(1024)]
        assert s_sealed[:16] == l_cur

    # 5. Exhaustive zero-bias Fermat-65537 limb-pair verification across ALL 2^32 - 1 = 4,294,967,295
    #    non-0xFFFFFFFF 32-bit words (`(hi, lo)` in `[0..65535]^2 \ {(65535, 65535)}`):
    #    For fixed `hi`, `lo >= hi` (`lo in hi .. lo_max`) maps bijectively via `lo - hi` onto
    #    `[0 .. lo_max - hi]`, and `lo < hi` (`lo in 0 .. hi - 1`) maps bijectively via
    #    `65537 - (hi - lo)` onto `[65537 - hi .. 65536]`. Accumulate exact interval counts over
    #    all 65,536 rows `hi = 0 .. 65535` and verify every residue `0..65536` occurs 65,535 times!
    diff_counts = [0] * (p_f4 + 1)
    for hi in range(65536):
        lo_max = 65534 if hi == 65535 else 65535
        if lo_max >= hi:
            r_hi = lo_max - hi
            diff_counts[0] += 1
            diff_counts[r_hi + 1] -= 1
        if hi > 0:
            r_lo = p_f4 - hi
            diff_counts[r_lo] += 1
            diff_counts[p_f4] -= 1
    residue_multiplicity = [0] * p_f4
    running = 0
    for r in range(p_f4):
        running += diff_counts[r]
        residue_multiplicity[r] = running
    assert all(c == 65535 for c in residue_multiplicity), "Non-uniform residue multiplicity mod 65537"
    assert sum(residue_multiplicity) == (1 << 32) - 1

    # Boundary word spot-checks comparing division-free `lo - hi` formula against `w % 65537`
    for w_test, expected_r in (
        (0x00000000, 0),
        (0x0000FFFF, 65535),
        (0x00010000, 65536),
        (0xFFFEFFFE, 0),
        (0xFFFEFFFF, 1),
        (0xFFFF0000, 2),
        (0xFFFFFFFE, 65536),
    ):
        lo_w = w_test & 0xFFFF
        hi_w = w_test >> 16
        got_r = (lo_w - hi_w) if lo_w >= hi_w else (p_f4 - (hi_w - lo_w))
        assert got_r == expected_r == (w_test % p_f4)

    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    return {
        "f83_rotary_pairs_checked": p83 * p83 * 2,
        "f83_counter_rot_triples_checked": p83 * p83 * p83,
        "f83i_unit_rotor_count": len(unit_rotors),
        "f83i_norm_products_checked": len(unit_rotors) * p83 * p83,
        "f65537_debruijn_steps_checked": p_f4 * 2,
        "f65537_rotary_grid_checked": len(grid_pts) * len(grid_pts),
        "f65537_u32_non_ffffffff_words_verified": (1 << 32) - 1,
        "f65537_exact_multiplicity_per_residue": 65535,
        "twogear_1024_moduli_checked": [65521, 65537],
        "finite_model_verify_ms": round(elapsed_ms, 3),
    }


def verify_wave2_finite_models() -> dict[str, int]:
    """Exhaustive / seeded exploration of small executable models of P11-P14.

    These are Python models of the engine's guards, not the engine."""
    rnd = random.Random(0x52304341)

    # P11: segments 1..4 hold one op each; a snapshot covering segments < 4 is installed.
    ops = {1: ("a", 1), 2: ("b", 2), 3: ("a", 3), 4: ("c", 4)}
    committed = {"a": 3, "b": 2, "c": 4}
    watermark = 4
    snapshot = {"a": 3, "b": 2}
    old_segs = [1, 2, 3]

    def recover(installed: bool, present: set[int]) -> tuple[dict[str, int], set[int]]:
        if installed:
            state, first = dict(snapshot), watermark
        else:
            state, first = {}, 1
        read = set(range(first, 5))
        assert read <= present, "recovery references an unlinked segment"
        for j in sorted(read):
            key, val = ops[j]
            state[key] = val
        return state, read

    p11_cuts = 0
    # phases: 0 before snapshot fsync, 1 before rename, 2 renamed (not yet durable),
    # 3 dir fsynced, unlinking (any subset may have persisted), 4 final dir fsync done.
    for phase in range(5):
        if phase < 3:
            removals = [set()]
        elif phase == 3:
            removals = [{s for k, s in enumerate(old_segs) if m >> k & 1} for m in range(8)]
        else:
            removals = [set(old_segs)]
        installs = [False] if phase < 2 else ([False, True] if phase == 2 else [True])
        for gone in removals:
            for installed in installs:
                state, read = recover(installed, {1, 2, 3, 4} - gone)
                assert state == committed and not (read & gone)
                p11_cuts += 1

    def open_log(frames: list[bool], tail_torn_ok: bool = True) -> tuple[str, list[bool]]:
        good = next((k for k, ok in enumerate(frames) if not ok), len(frames))
        if any(frames[good + 1 :]):
            return "corrupt", frames
        return "ok", frames[:good] if tail_torn_ok else frames

    p11_logs = 0
    for n in range(1, 9):
        for mask in range(1 << n):
            frames = [bool(mask >> k & 1) for k in range(n)]
            interior = any(not frames[i] and any(frames[i + 1 :]) for i in range(n))
            status, after = open_log(frames)
            assert (status == "corrupt") == interior
            assert after == frames if interior else all(after)
            p11_logs += 1

    # P12: seeded DAGs; level-by-level marking (as in the engine) against a path-distance oracle.
    p12_dags = 300
    for _ in range(p12_dags):
        n = rnd.randint(2, 10)
        parents = [rnd.sample(range(k), min(k, rnd.choice((0, 1, 1, 2)))) for k in range(n)]
        heads = rnd.sample(range(n), rnd.randint(1, 2))
        tags = rnd.sample(range(n), rnd.randint(0, 1))
        mounts = rnd.sample(range(n), rnd.randint(0, 1))
        h = rnd.randint(1, 4)
        # commit k owns tree ("t", k) -> blob ("b", k) and a gitlink to commit k // 2
        link = [k // 2 for k in range(n)]
        base = {k: rnd.randrange(k) for k in range(1, n) if rnd.random() < 0.5}
        level, near = list(heads), set()
        for depth in range(h + 1):
            fresh = [c for c in level if c not in near]
            near.update(fresh)
            level = [p for c in fresh for p in parents[c]]
        stack = [("c", c) for c in near] + [("x", c) for c in tags + mounts]
        kept: set[tuple[str, int]] = set()
        while stack:
            kind, k = node = stack.pop()
            if node in kept:
                continue
            kept.add(node)
            if kind in ("c", "x", "g"):
                stack.append(("t" if kind != "g" else "gt", k))
            elif kind == "t":
                stack += [("b", k), ("g", link[k])]
            elif kind == "gt":
                stack.append(("b", k))
            elif kind == "b" and k in base:
                stack.append(("b", base[k]))

        def within(c: int, d: int) -> set[int]:
            return {c}.union(*(within(p, d - 1) for p in parents[c])) if d else {c}

        oracle = set().union(*(within(c, h) for c in heads))
        assert near == oracle
        for c in oracle:
            assert {("c", c), ("t", c), ("b", c), ("g", link[c]), ("gt", link[c])} <= kept
        for c in tags + mounts:
            assert {("x", c), ("t", c), ("b", c)} <= kept
        for kind, k in list(kept):
            while kind == "b" and k in base:
                k = base[k]
                assert ("b", k) in kept

    # P13: every reachable receiver state for 6 frames, window 4, two lease epochs; any
    # datagram ever sent may arrive at any time (drop, duplication and reordering).
    frames_n, window = 6, 4
    start = (0, 0, frozenset(), ())  # epoch, next, held, payloads delivered in this epoch
    seen, todo = {start}, [start]
    while todo:
        epoch, nxt, held, done = todo.pop()
        succ = []
        if epoch == 0:
            succ.append((1, 0, frozenset(), ()))  # preemption purges the session
        for ep in (0, 1):
            for seq in range(frames_n):
                if ep != epoch or seq < nxt or seq in held or seq - nxt >= window:
                    continue
                buf, at, out = set(held) | {seq}, nxt, done
                while at in buf:
                    buf.remove(at)
                    out += (at,)
                    at += 1
                succ.append((epoch, at, frozenset(buf), out))
        for state in succ:
            assert state[3] == tuple(range(state[1])), "payload lost, repeated or reordered"
            assert all(state[1] < s < state[1] + window for s in state[2])
            if state not in seen:
                seen.add(state)
                todo.append(state)
    assert any(s[1] == frames_n for s in seen)
    # The real width: 200 frames, window 64, seeded drop / duplication / reordering.
    nxt, held64, done64, peak = 0, set(), [], 0
    while nxt < 200:
        seq = rnd.randrange(max(0, nxt - 8), min(200, nxt + 72))
        if seq < nxt or seq in held64 or seq - nxt >= 64 or (seq == nxt and rnd.random() < 0.97):
            continue
        held64.add(seq)
        while nxt in held64:
            held64.remove(nxt)
            done64.append(nxt)
            nxt += 1
        bitmap = sum(1 << (s - nxt - 1) for s in held64)
        assert bitmap < 1 << 63  # bit i is next + 1 + i: at most 63 frames held
        peak = max(peak, len(held64))
    assert done64 == list(range(200))
    for u in range(83):
        for k in range(83):
            assert ((u + k) % 83 + (7 - u - k) % 83) % 83 == 7

    # P14: 128 buckets of (signed count, key XOR, hash mod 65537); cache against rebuild.
    def entry(i: int) -> tuple[tuple[int, ...], int, int]:
        hit = tuple(sorted({0, *(rnd.randrange(128) for _ in range(6))}))
        return hit, rnd.getrandbits(128), rnd.randrange(65537)

    def apply(arr: list[list[int]], e, sign: int) -> None:
        for i in e[0]:
            arr[i][0] += sign
            arr[i][1] ^= e[1]
            arr[i][2] = (arr[i][2] + sign * e[2]) % 65537

    pool = [entry(i) for i in range(24)]
    cache = [[0, 0, 0] for _ in range(128)]
    live: set[int] = set()
    p14_ops = 200
    for _ in range(p14_ops):
        i = rnd.randrange(len(pool))
        apply(cache, pool[i], -1 if i in live else 1)
        live ^= {i}
        rebuilt = [[0, 0, 0] for _ in range(128)]
        for j in sorted(live, reverse=True):
            apply(rebuilt, pool[j], 1)
        assert cache == rebuilt

    return {
        "p11_crash_cut_states": p11_cuts,
        "p11_frame_damage_patterns": p11_logs,
        "p12_seeded_dags": p12_dags,
        "p13_receiver_states": len(seen),
        "p13_window64_peak_held": peak,
        "p14_cache_ops_vs_rebuild": p14_ops,
    }


def verify_wave34_finite_models() -> dict[str, int]:
    """Exhaustive / seeded exploration of small executable models of P15-P17.

    These are Python models of the engine's guards, not the engine.  Each part also removes
    or weakens a guard, or records where the engine does not have it."""
    return {**_p15_model(), **_p16_model(), **_p17_model()}


# P15 state: (hot, cold, active, slabs, ridx, snap, wal, truth, next_key), all immutable.
# `hot` maps key -> (segment, lifecycle); `cold` maps (segment, key) -> lifecycle, the rest of
# a cold record being its `.ridx` entry; `snap` is (hot, cold, wal position).
_P15_KEYS, _P15_SEG_RECORDS = 4, 2
_P15_EMPTY = (
    frozenset(), frozenset(), 1, frozenset({(1, ())}), frozenset(),
    (frozenset(), frozenset(), 0), (), frozenset(), 0,
)


def _p15_view(hot, cold, ridx) -> dict[int, tuple[int, int]]:
    """Lookup over (Hot union Cold_ridx)."""
    index = dict(ridx)
    view = {}
    for (seg, key), life in cold:
        assert key in index[seg], "cold reference without an index entry"
        view[key] = (seg, life)
    hot = dict(hot)
    assert not set(hot) & set(view), "a key is hot and cold"
    view.update(hot)
    return view


def _p15_recover(disk) -> dict[int, tuple[int, int]] | None:
    """Open from `index.snap` plus WAL replay.  `None`: a cold reference dangles."""
    slabs, ridx, (hot, cold, at), wal = disk
    slabs, index = dict(slabs), dict(ridx)
    view = dict(hot)
    for (seg, key), life in cold:
        keys = index.get(seg, slabs.get(seg))  # a lost `.ridx` is rebuilt from its slab
        if keys is None or key not in keys:
            return None
        view[key] = (seg, life)
    for frame in wal[at:]:
        if frame[0] == "set":
            view[frame[1]] = (frame[2], frame[3])
        elif frame[0] == "drop":
            view.pop(frame[1], None)
        elif frame[0] == "evac":
            for key in frame[1]:
                view[key] = (frame[2], view[key][1])
    assert all(seg in slabs for seg, _ in view.values()), "live location in an unlinked slab"
    return view


def _p15_step(state, op: str, release: bool = True):
    """Applies `op`; returns (new state, logical lookup, disk states at every crash cut)."""
    hot, cold, active, slabs, ridx, snap, wal, truth, nkey = state
    hot, cold, slabs, ridx, truth = dict(hot), dict(cold), dict(slabs), dict(ridx), dict(truth)
    cuts = []

    def cut() -> None:
        cuts.append((tuple(slabs.items()), tuple(ridx.items()), snap, wal))

    def log(frame) -> None:
        nonlocal wal
        wal += (frame,)
        cut()

    def thaw(match) -> None:
        for seg, key in [sk for sk in cold if match(*sk)]:
            hot[key] = (seg, cold.pop((seg, key)))

    def write_snapshot(pinned=None) -> None:
        nonlocal snap, wal
        for key, (seg, life) in list(hot.items()):  # evict clean sealed keys
            if seg != active and seg != pinned and key in ridx.get(seg, ()):
                cold[(seg, key)] = life
                del hot[key]
        snap = (frozenset(hot.items()), frozenset(cold.items()), len(wal))
        cut()  # renamed and directory fsynced
        wal, snap = (), (snap[0], snap[1], 0)  # prune superseded WAL
        cut()

    def roll() -> None:
        nonlocal active
        ridx[active] = slabs[active]
        cut()
        active += 1
        slabs[active] = ()
        cut()

    def append(key: int) -> None:
        if len(slabs[active]) == _P15_SEG_RECORDS:
            roll()
        slabs[active] += (key,)
        cut()

    def release_segment(seg: int) -> None:
        thaw(lambda s, _: s == seg)
        if release and any(s == seg for (s, _), _ in snap[1]):
            write_snapshot(pinned=seg)

    def unlink(seg: int) -> None:
        del ridx[seg]
        cut()
        del slabs[seg]
        cut()

    where = {**{k: v for (_, k), v in cold.items()}, **{k: v for k, (_, v) in hot.items()}}
    sealed = sorted(s for s in slabs if s != active)
    if op == "put" and nkey < _P15_KEYS:
        append(nkey)
        hot[nkey] = (active, 1)
        truth[nkey] = (active, 1)
        log(("set", nkey, active, 1))
        nkey += 1
    elif op in ("tombstone", "revive"):
        old, new = (1, 0) if op == "tombstone" else (0, 1)
        keys = sorted(k for k, life in where.items() if life == old)
        if keys:
            key = keys[0]
            thaw(lambda _, k: k == key)  # a write to a cold record moves it back
            seg = hot[key][0]
            hot[key] = truth[key] = (seg, new)
            log(("set", key, seg, new))
    elif op == "reclaim":
        for key in sorted(k for k, life in where.items() if life == 0):
            thaw(lambda _, k: k == key)
            del hot[key], truth[key]
            log(("drop", key))
    elif op == "roll" and slabs[active]:
        roll()
    elif op == "snapshot":
        write_snapshot()
    elif op == "compact" and sealed:
        seg = sealed[0]
        release_segment(seg)
        keys = tuple(sorted(k for k, (s, _) in hot.items() if s == seg))
        for key in keys:
            if len(slabs[active]) == _P15_SEG_RECORDS:
                roll()
            append(key)
        # One destination per frame, as recorded in the WAL.
        for dst in sorted(s for s in slabs if s != seg):
            moved = tuple(k for k in keys if k in slabs[dst])
            if moved:
                for key in moved:
                    hot[key] = truth[key] = (dst, hot[key][1])
                log(("evac", moved, dst))
        log(("unlink", seg))
        unlink(seg)
    elif op == "reopen":
        view = _p15_recover((tuple(slabs.items()), tuple(ridx.items()), snap, wal))
        assert view is not None
        hot = dict(view)
        cold = {}
        for (seg, key), life in snap[1]:  # 0x80 section: cold again unless the WAL changed it
            if view.get(key) == (seg, life):
                cold[(seg, key)] = life
                del hot[key]
    new = (
        frozenset(hot.items()), frozenset(cold.items()), active, frozenset(slabs.items()),
        frozenset(ridx.items()), snap, wal, frozenset(truth.items()), nkey,
    )
    return new, truth, cuts


_P15_OPS = ("put", "tombstone", "revive", "reclaim", "roll", "snapshot", "compact", "reopen")


def _p15_check(state, op, release=True):
    """(new state, cuts checked, dangling cuts)."""
    before = dict(state[7])
    new, truth, cuts = _p15_step(state, op, release)
    dangling = 0
    # A frame commits one key or one destination, so each key is at its old or new record.
    for disk in cuts:
        got = _p15_recover(disk)
        if got is None:
            dangling += 1
            continue
        for key in range(_P15_KEYS):
            assert got.get(key) in (before.get(key), truth.get(key)), f"{op}: lost update"
    if not dangling:
        assert _p15_view(new[0], new[1], new[4]) == truth, f"{op}: lookup changed"
    return new, len(cuts), dangling


def _p15_model() -> dict[str, int]:
    depth = 7
    seen, level = {_P15_EMPTY}, [_P15_EMPTY]
    cut_count = 0
    for _ in range(depth):
        fresh = []
        for state in level:
            for op in _P15_OPS:
                new, cuts, dangling = _p15_check(state, op)
                assert not dangling, f"{op}: dangling cold reference"
                cut_count += cuts
                if new not in seen:
                    seen.add(new)
                    fresh.append(new)
        level = fresh
    rnd = random.Random(0x503135)
    for _ in range(50):
        state = _P15_EMPTY
        for _ in range(40):
            state, cuts, dangling = _p15_check(state, rnd.choice(_P15_OPS))
            assert not dangling
            cut_count += cuts
    # Negative control: without the pre-unlink snapshot a cut must dangle.
    state = _P15_EMPTY
    for op in ("put", "put", "roll", "snapshot"):
        state = _p15_check(state, op)[0]
    assert state[1], "nothing went cold"
    unguarded = _p15_check(state, "compact", release=False)[2]
    assert unguarded > 0
    return {
        "p15_reachable_states_depth7": len(seen),
        "p15_crash_cuts": cut_count,
        "p15_dangling_cuts_without_release": unguarded,
    }


# P16: files are mutable byte strings ("inodes"); names map to them.  A record is
# `R, length, payload, tag`; a cell is 8 bytes `C, 5 payload, 2 tag`, all zero when padding.
def _p16_record(payload: bytes) -> bytes:
    body = bytes((0x52, len(payload))) + payload
    return body + hashlib.sha256(body).digest()[:4]


def _p16_cell(payload: bytes) -> bytes:
    body = b"C" + payload
    return body + hashlib.sha256(body).digest()[:2]


def _p16_scrub(views: list[tuple[str, bytearray, int]], refs: set[int]) -> bool:
    """True if every byte range below each watermark passes its check. `refs`: offsets of the
    cells something live points at."""
    for name, data, extent in views:
        if len(data) < extent:
            return False
        at = 0
        while at < extent:
            if name.startswith("cells"):
                cell, at = bytes(data[at : at + 8]), at + 8
                if cell == bytes(8):
                    if at - 8 in refs:
                        return False  # as `scrubCells`: zeros are padding only if unreferenced
                elif cell != _p16_cell(cell[1:6]):
                    return False
            else:
                if at + 6 > extent:
                    return False
                end = at + 6 + data[at + 1]
                if end > extent or data[at:end] != _p16_record(bytes(data[at + 2 : end - 4])):
                    return False
                at = end
    return True


def _p16_model() -> dict[str, int]:
    ops = ("append", "cell", "roll", "compact", "prune_wal", "compact_cells")

    def apply(fs: dict, op: str, n: int) -> None:
        segs = sorted(k for k in fs if k.startswith("seg"))
        active = segs[-1]
        if op == "append":
            fs[active] += _p16_record(bytes((n, n + 1)))
            fs["wal"] += _p16_record(b"w")
        elif op == "cell":
            fs["cells"] += _p16_cell(bytes((n,) * 5))
        elif op == "roll":
            fs[f"seg{int(active[3:]) + 1:03d}"] = bytearray()
        elif op == "compact" and len(segs) > 1:
            fs[active] += fs[segs[0]]  # copy forward, then unlink the name
            del fs[segs[0]]
        elif op == "prune_wal":
            fs["wal"] = bytearray()  # a new file; the old inode is only unlinked
        elif op == "compact_cells":
            new = bytearray(fs["cells"])
            new[:8] = bytes(8)  # drop a dead block into a new file
            fs["cells"] = new

    base = {"seg001": bytearray(), "cells": bytearray(), "wal": bytearray()}
    for n, op in enumerate(("append", "cell", "append", "roll", "append", "cell")):
        apply(base, op, n)

    sequences = 0
    for length in range(5):
        for code in range(len(ops) ** length):
            fs = {k: bytearray(v) for k, v in base.items()}
            sealed = [k for k in fs if k.startswith("seg")][:-1]
            pinned = [(k, v, len(v)) for k, v in fs.items()]  # open descriptors
            image = [bytes(v) for _, v, _ in pinned]
            clone = {k: v if k in sealed else bytearray(v) for k, v in fs.items()}
            for n in range(length):
                apply(fs, ops[code // len(ops) ** n % len(ops)], 10 + n)
            assert [bytes(v[:e]) for _, v, e in pinned] == image, "pinned bytes changed"
            assert [bytes(clone[k]) for k, _, _ in pinned] == image, "clone changed"
            assert _p16_scrub(pinned, set(range(0, len(image[1]), 8)))
            sequences += 1

    pinned = [(k, v, len(v)) for k, v in base.items()]
    flips = 0
    refs = set(range(0, len(base["cells"]), 8))  # every cell of the prefix is live
    for name, data, extent in list(pinned):
        for at in range(extent):
            for mask in (0x01, 0x80, 0xFF):
                data[at] ^= mask
                image = [bytes(v) for v in base.values()]
                assert not _p16_scrub(pinned, refs), f"undetected flip in {name} at {at}"
                assert image == [bytes(v) for v in base.values()], "scrub wrote"
                data[at] ^= mask
                flips += 1
        data += b"\xff\xff"  # a torn append past the watermark is not judged
        assert _p16_scrub(pinned, refs)
        del data[extent:]
    # A whole cell zeroed: a finding where it is referenced, padding where it is not.
    detected = padding = 0
    cells = base["cells"]
    for at in range(0, len(cells), 8):
        saved = bytes(cells[at : at + 8])
        cells[at : at + 8] = bytes(8)
        detected += not _p16_scrub(pinned, refs)
        padding += _p16_scrub(pinned, refs - {at})
        cells[at : at + 8] = saved
    assert detected == padding == len(cells) // 8
    return {
        "p16_writer_sequences": sequences,
        "p16_byte_flips_detected": flips,
        "p16_zeroed_live_cells_detected": detected,
        "p16_unreferenced_zero_cells_accepted": padding,
    }


# P17: object i may refer to lower ids only, so graphs are acyclic.
def _p17_closure(edges: list[tuple[int, ...]], roots) -> set[int]:
    out: set[int] = set()
    todo = list(roots)
    while todo:
        x = todo.pop()
        if x not in out:
            out.add(x)
            todo += edges[x]
    return out


def _p17_cycle(edges, wants, haves, dst: set[int]) -> int:
    """One transfer as in `replicate/serve.rs`: history of the haves and the trees of the tips
    are pruned (here: any set between tips and closure), then only missing ids are sent."""
    full = _p17_closure(edges, haves)
    checked = 0
    for known in (full, set(haves)):
        plan: list[int] = []
        seen: set[int] = set()

        def visit(x: int) -> None:
            if x not in known and x not in seen:
                seen.add(x)
                for y in edges[x]:
                    visit(y)
                plan.append(x)

        for w in wants:
            visit(w)
        sent = [x for x in plan if x not in dst]
        assert not set(sent) & full, "an object of Closure(Haves) was sent again"
        have = set(dst)
        for x in sent:  # every prefix, so an interrupted cycle too
            assert all(y in have for y in edges[x]), "prefix not closed"
            have.add(x)
        assert _p17_closure(edges, wants) <= have, "wants not closed"
        assert len(sent) == len(set(sent))
        checked += 1
    return checked


def _p17_update(refs: dict, updates: list, held: set, crash_at: int | None) -> bool:
    """`update` in `replicate/serve.rs`: check all, then delete, then set one ref at a time."""
    for name, old, new in updates:
        if refs.get(name) != old or (new is not None and new not in held):
            return False
    ordered = sorted(updates, key=lambda u: u[2] is not None)
    for name, _, new in ordered[:crash_at]:
        if new is None:
            del refs[name]
        else:
            refs[name] = new
    return True


def _p17_model() -> dict[str, int]:
    def subsets(n: int):
        return [tuple(i for i in range(n) if m >> i & 1) for m in range(1 << n)]

    transfers = 0
    n = 4
    choices = [subsets(i) for i in range(n)]
    for code in range(1 << (n * (n - 1) // 2)):
        edges, shift = [], 0
        for i in range(n):
            edges.append(choices[i][code >> shift & ((1 << i) - 1)])
            shift += i
        for held in subsets(n):
            dst = set(held)
            if _p17_closure(edges, dst) != dst:
                continue
            for haves in subsets(n):
                if not set(haves) <= dst:
                    continue
                for wants in subsets(n)[1:]:
                    transfers += _p17_cycle(edges, wants, haves, dst)
    rnd = random.Random(0x503137)
    for _ in range(300):
        size = rnd.randint(5, 14)
        edges = [tuple(rnd.sample(range(i), min(i, rnd.randint(0, 3)))) for i in range(size)]
        dst = _p17_closure(edges, rnd.sample(range(size), rnd.randint(0, 3)))
        haves = rnd.sample(sorted(dst), rnd.randint(0, min(3, len(dst))))
        transfers += _p17_cycle(edges, rnd.sample(range(size), rnd.randint(1, 3)), haves, dst)

    # Refs a, b, c over objects 0..2; object 2 is absent from D.
    values = (None, 0, 1, 2)
    held = {0, 1}
    vectors = [
        {k: v for k, v in zip("abc", (x, y, z)) if v is not None}
        for x in (None, 0, 1) for y in (None, 0, 1) for z in (None, 0, 1)
    ]
    updates_checked = partial = 0
    for before in vectors:
        for code in range(len(values) ** 3):
            target = [values[code // 4**i % 4] for i in range(3)]
            for stale in (None, "a", "b", "c"):
                updates = [
                    (k, before.get(k) if k != stale else 1 - (before.get(k) or 0), v)
                    for k, v in zip("abc", target)
                    if before.get(k) != v or k == stale
                ]
                after = dict(before)
                ok = _p17_update(after, updates, held, None)
                wanted = {k: v for k, v in zip("abc", target) if v is not None}
                if not ok:
                    assert after == before, "a refused update changed a ref"
                elif stale is None:
                    assert after == wanted
                updates_checked += 1
                if not ok or stale is not None:
                    continue
                for crash_at in range(len(updates)):
                    cut = dict(before)
                    _p17_update(cut, updates, held, crash_at)
                    assert set(cut.values()) <= held, "ref to a missing object after a crash"
                    partial += cut not in (before, wanted)
                    # the next cycle reads the refs again and completes the change
                    again = [(k, cut.get(k), wanted.get(k)) for k in "abc" if cut.get(k) != wanted.get(k)]
                    assert _p17_update(cut, again, held, None) and cut == wanted
    assert partial > 0, "the model must show that a crash can leave a partial ref vector"
    return {
        "p17_transfers": transfers,
        "p17_ref_updates": updates_checked,
        "p17_partial_ref_vectors_at_crash_cuts": partial,
    }


# P18: a tree is a tuple of (name, child); a blob is bytes.  Equal values stand for equal ids.
def _p18_walk(tree, prefix, match, barren, blobs, out, path=(), depth=0, limit=99, keyed=True):
    """`search` in `rust/rocaos-cli/src/grep.rs`; `barren is None` is the uncached walk."""
    for name, child in tree:
        here = path + (name,)
        inside = here[: len(prefix)] == prefix
        if isinstance(child, bytes):
            if not inside:
                continue
            if barren is None:
                lines = match(child)
            else:
                if child not in blobs:
                    blobs[child] = match(child)
                lines = blobs[child]
            out += [(here, n) for n in lines]
            continue
        above = prefix[: len(here)] == here
        if not (inside or above) or (barren is not None and inside and child in barren):
            continue
        if depth + 1 > limit:
            raise RecursionError("tree is nested too deeply")
        before = len(out)
        _p18_walk(child, prefix, match, barren, blobs, out, here, depth + 1, limit, keyed)
        whole = here[: len(prefix)] == prefix
        if barren is not None and (whole or not keyed) and len(out) == before:
            barren.add(child)


def _p18_model() -> dict[str, int]:
    rnd = random.Random(0x503138)
    match = lambda body: [i for i, line in enumerate(body.split(b"\n")) if b"x" in line]
    walks = unkeyed_wrong = 0
    for _ in range(400):
        pool: list = [b"", b"a", b"x", b"a\nx", b"a\nb"]
        for _ in range(6):
            names = sorted(rnd.sample("abc", rnd.randint(1, 3)))
            pool.append(tuple((n, rnd.choice(pool)) for n in names))
        root = tuple((n, rnd.choice(pool)) for n in "abc")
        for prefix in ((), ("a",), ("b", "a"), ("c", "c", "a")):
            plain: list = []
            _p18_walk(root, prefix, match, None, {}, plain)
            cached: list = []
            _p18_walk(root, prefix, match, set(), {}, cached)
            assert cached == plain == sorted(plain), "P18: cached search differs"
            walks += 1
            # Within one search the `whole` test is redundant: a directory above the prefix is
            # finished only after everything inside it.  A set kept across searches needs it.
            for keyed in (True, False):
                shared: set = set()
                _p18_walk(root, prefix, match, shared, {}, [], keyed=keyed)
                again: list = []
                _p18_walk(root, (), match, shared, {}, again)
                full: list = []
                _p18_walk(root, (), match, None, {}, full)
                if keyed:
                    assert again == full, "P18: a shared keyed barren set changed a result"
                else:
                    unkeyed_wrong += again != full
    assert unkeyed_wrong > 0, "the prefix class must matter across searches"
    # A barren tree met again beyond the depth limit: only the uncached walk refuses it.
    deep = (("d", (("f", b"a"),)),)
    root = (("a", deep), ("b", (("c", deep),)))
    _p18_walk(root, (), match, set(), {}, [], limit=2)
    try:
        _p18_walk(root, (), match, None, {}, [], limit=2)
        depth_gap = 0
    except RecursionError:
        depth_gap = 1
    assert depth_gap == 1

    # Pike VM for `(a|a)*b`-like programs: at most one visit per instruction per position.
    program = [("split", 1, 6), ("split", 2, 4), ("byte", "a"), ("jmp", 0), ("byte", "a"),
               ("jmp", 0), ("byte", "b"), ("match",)]
    vm_runs = 0
    for n in range(9):
        for code in range(1 << n):
            line = "".join("ab"[code >> i & 1] for i in range(n))
            now, work = [], 0
            for at in range(n + 1):
                seen: set[int] = set()
                stack = [0] + now[::-1]
                waiting = []
                while stack:
                    pc = stack.pop()
                    if pc in seen:
                        continue
                    seen.add(pc)
                    op = program[pc]
                    if op[0] == "split":
                        stack += [op[2], op[1]]
                    elif op[0] == "jmp":
                        stack.append(op[1])
                    else:
                        waiting.append(pc)
                work += len(seen)
                assert work <= (at + 1) * len(program), "P18: NFA bound"
                now = [pc + 1 for pc in waiting
                       if program[pc][0] == "byte" and at < n and line[at] == program[pc][1]]
            vm_runs += 1
    return {"p18_walks": walks, "p18_unkeyed_barren_wrong": unkeyed_wrong,
            "p18_depth_limit_divergences": depth_gap, "p18_nfa_lines": vm_runs}


# P19: one delta base of a tree that `index.snap` omits.  State: (segment of the base,
# unlinked segments, recorded segments, segment named by the snapshot, WAL frames after it).
def _p19_replays(state) -> bool:
    """Opening: replay the frames over the snapshot; a GC frame parses the omitted tree."""
    seg, gone, _, at, wal = state
    for frame in wal:
        if frame[0] == "move":
            at = frame[2] if at == frame[1] else at
        elif at in gone:
            return False
    return at == seg and seg not in gone


def _p19_model(steps: int = 6) -> dict[str, int]:
    """`compact` unlinks the source; `repost` (a reclaimed base written again) leaves it;
    `reopen` rebuilds the recorded set from the snapshot and the replayed frames."""

    def search(on_move: bool, on_replay: bool):
        start = (1, frozenset(), frozenset({1}), 1, ())
        level, states, first_bad = [(start, ())], 1, None
        for _ in range(steps):
            nxt = []
            for (seg, gone, recorded, at, wal), ops in level:
                for op in ("gc", "snapshot", "compact", "repost", "reopen"):
                    if op == "gc":
                        new = (seg, gone, recorded, at, wal + (("gc",),))
                    elif op == "snapshot":
                        new = (seg, gone, frozenset({seg}), seg, ())
                    elif op == "reopen":
                        seen = {at}
                        for frame in wal:
                            if on_replay and frame[0] == "move" and frame[1] in seen:
                                seen.add(frame[2])
                        new = (seg, gone, frozenset(seen), at, wal)
                    else:
                        now, named, tail = recorded, at, wal
                        if op == "compact" and seg in now:  # `releaseColdSegment`
                            now, named, tail = frozenset({seg}), seg, ()
                        dst = seg + 1
                        if on_move and seg in now:  # `noteRecordMoved`
                            now = now | {dst}
                        left = gone | {seg} if op == "compact" else gone
                        new = (dst, left, now, named, tail + (("move", seg, dst),))
                    states += 1
                    if not _p19_replays(new):
                        first_bad = first_bad or ops + (op,)
                        continue
                    nxt.append((new, ops + (op,)))
            level = nxt
        return states, first_bad

    _, before = search(False, False)
    _, runtime_only = search(True, False)
    states, engine = search(True, True)
    assert before == ("compact", "gc", "compact"), before
    assert runtime_only and len(runtime_only) == 4 and "reopen" in runtime_only, runtime_only
    assert engine is None, engine
    return {"p19_states_explored": states,
            "p19_unrecorded_shortest_failure_steps": len(before),
            "p19_replay_unrecorded_shortest_failure_steps": len(runtime_only)}


# P20: a flat commit is {path: (mode, id)}; its trees are built bottom up and compared by value.
def _p20_tree(files: dict):
    names: dict = {}
    for path, leaf in files.items():
        names.setdefault(path[0], {})[path[1:]] = leaf
    return tuple(sorted(
        (n, below[()] if () in below else _p20_tree(below)) for n, below in names.items()))


def _p20_at(tree, path, read: list):
    for name in path:
        if not tree or isinstance(tree[0], int):
            return None
        read.append(tree)
        tree = dict(tree).get(name)
    return tree


def _p20_model() -> dict[str, int]:
    rnd = random.Random(0x503230)
    paths = [("a",), ("d", "a"), ("d", "e", "a"), ("s", "a")]
    queries = paths + [("d",), ("d", "e"), ("none",)]
    compared = mode_only = 0
    for _ in range(300):
        files: dict = {}
        history = []
        for _ in range(rnd.randint(1, 8)):
            path = rnd.choice(paths)
            if rnd.random() < 0.25:
                files.pop(path, None)
            else:
                files[path] = (rnd.choice((0o100644, 0o100755)), rnd.randint(0, 2))
            history.append(dict(files))
        for floor in range(len(history)):  # commits below `floor` are pruned
            for query in queries:
                for i in range(len(history) - 1, floor - 1, -1):
                    root = i == 0
                    if not root and i == floor:
                        break  # horizon floor: a boundary, not an introduction
                    read: list = []
                    new = _p20_at(_p20_tree(history[i]), query, read)
                    old = None if root else _p20_at(_p20_tree(history[i - 1]), query, read)
                    assert len(read) <= 2 * len(query), "P20: more than the path spine was read"

                    def full(state):
                        sub = {p[len(query):]: v for p, v in state.items()
                               if p[: len(query)] == query}
                        return sub[()] if () in sub else _p20_tree(sub) if sub else None

                    expect = full(history[i]) != (None if root else full(history[i - 1]))
                    assert (new != old) == expect, "P20: spine differs from full expansion"
                    compared += 1
                    if new != old and new and old and isinstance(new[0], int):
                        mode_only += new[1] == old[1]
    assert mode_only > 0, "a chmod must be a modification"
    return {"p20_commit_path_comparisons": compared, "p20_mode_only_changes": mode_only}


def verify_wave64_finite_models() -> dict[str, int]:
    """Small executable models of P18-P20.  P19 also models the engine without destination
    recording, at run time or in replay, and must find both failures; P20 models no engine code."""
    return {**_p18_model(), **_p19_model(), **_p20_model()}


# ---------------------------------------------------------------------------
# 6. `/usr/local/bin/forematics` Runner & `rocaos_theorem_cards.json` Export
# ---------------------------------------------------------------------------


def run_forematics(
    mm_path: Path, cards: list[TheoremCard]
) -> tuple[float | None, dict[str, float | None]]:
    """Timings are `None` when the `forematics` binary is not installed."""
    forematics_bin = Path("/usr/local/bin/forematics")
    if not forematics_bin.is_file():
        return None, {c.label: None for c in cards}
    env = dict(os.environ)
    env["OMP_NUM_THREADS"] = "2"

    # Full-database verification timing (median of 5 hot runs after 1 cold check)
    full_samples: list[float] = []
    for run_idx in range(6):
        t0 = time.perf_counter()
        proc = subprocess.run(
            [str(forematics_bin), str(mm_path)],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
        dt_ms = (time.perf_counter() - t0) * 1000.0
        if proc.returncode != 0:
            raise RuntimeError(
                f"forematics failed (exit {proc.returncode}):\n{proc.stdout}\n{proc.stderr}"
            )
        if run_idx > 0:
            full_samples.append(dt_ms)
    full_samples.sort()
    full_median_ms = round(full_samples[len(full_samples) // 2], 3)

    per_thm_ms: dict[str, float] = {}
    for card in cards:
        t0 = time.perf_counter()
        proc = subprocess.run(
            [str(forematics_bin), str(mm_path), card.label],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )
        dt_ms = (time.perf_counter() - t0) * 1000.0
        if proc.returncode != 0:
            raise RuntimeError(
                f"forematics failed on {card.label} (exit {proc.returncode}):\n{proc.stderr}"
            )
        per_thm_ms[card.label] = round(dt_ms, 3)

    return full_median_ms, per_thm_ms


def main() -> None:
    import argparse
    import shutil

    parser = argparse.ArgumentParser(description="Build and/or verify RoCAOS Metamath invariants.")
    parser.add_argument(
        "--verify-only",
        action="store_true",
        help="Read-only verification of committed rocaos_invariants.mm and rocaos_theorem_cards.json.",
    )
    args = parser.parse_args()

    out_dir = Path(__file__).resolve().parent
    mm_path = out_dir / "rocaos_invariants.mm"
    cards_path = out_dir / "rocaos_theorem_cards.json"

    if args.verify_only:
        assert mm_path.is_file(), f"Missing {mm_path}"
        assert cards_path.is_file(), f"Missing {cards_path}"
        mm_src = mm_path.read_text(encoding="ascii")
        expected_mm = build_rocaos_mm()
        assert mm_src == expected_mm, "rocaos_invariants.mm is out of sync with build_rocaos_mm()"
        t_py0 = time.perf_counter()
        cards = IndependentMMVerifier().verify(mm_src)
        py_verify_ms = round((time.perf_counter() - t_py0) * 1000.0, 3)
        present_labels = {c.label for c in cards}
        missing = set(CORE_THEOREM_LABELS) - present_labels
        assert not missing, f"Missing required core theorems: {sorted(missing)}"
        saved = json.loads(cards_path.read_text(encoding="ascii"))
        mm_sha256 = hashlib.sha256(mm_src.encode("ascii")).hexdigest()
        assert saved["database_sha256"] == mm_sha256, "database_sha256 mismatch"
        assert saved["placeholder_count"] == 0, "placeholder_count must be 0"
        assert saved["total_theorems_proved"] == len(cards), "theorem count mismatch"
        saved_by_label = {tc["label"]: tc for tc in saved["theorem_cards"]}
        for c in cards:
            assert saved_by_label[c.label]["card_sha256"] == c.card_hash, f"card_sha256 mismatch on {c.label}"
        finite_report = verify_finite_models()
        assert saved["wave2_finite_model_checks"] == verify_wave2_finite_models(), "wave2 model report"
        assert saved["wave34_finite_model_checks"] == verify_wave34_finite_models(), "wave3/4 model report"
        assert saved["wave64_finite_model_checks"] == verify_wave64_finite_models(), "wave6.4 model report"
        fbin = shutil.which("forematics") or (
            "/usr/local/bin/forematics" if Path("/usr/local/bin/forematics").is_file() else None
        )
        f_note = "skipped (forematics binary not installed)"
        if fbin is not None:
            proc = subprocess.run([fbin, str(mm_path)], capture_output=True, text=True, check=False)
            if proc.returncode != 0:
                raise RuntimeError(f"forematics failed:\n{proc.stdout}\n{proc.stderr}")
            f_note = f"forematics OK ({fbin})"
        print(
            f"[OK] Verified {mm_path.name} ({len(cards)} $p theorems, 0 '?' placeholders) "
            f"in {py_verify_ms:.3f} ms | finite models: {finite_report['finite_model_verify_ms']} ms | {f_note}"
        )
        return

    t_build0 = time.perf_counter()
    mm_src = build_rocaos_mm()
    mm_path.write_text(mm_src, encoding="ascii")
    build_ms = round((time.perf_counter() - t_build0) * 1000.0, 3)

    t_py0 = time.perf_counter()
    verifier = IndependentMMVerifier()
    cards = verifier.verify(mm_src)
    py_verify_ms = round((time.perf_counter() - t_py0) * 1000.0, 3)

    present_labels = {c.label for c in cards}
    missing = set(CORE_THEOREM_LABELS) - present_labels
    assert not missing, f"Missing required core theorems: {sorted(missing)}"

    forematics_total_ms, per_thm_ms = run_forematics(mm_path, cards)
    finite_report = verify_finite_models()
    wave2_report = verify_wave2_finite_models()
    wave34_report = verify_wave34_finite_models()
    wave64_report = verify_wave64_finite_models()

    mm_bytes = mm_src.encode("ascii")
    mm_sha256 = hashlib.sha256(mm_bytes).hexdigest()
    total_rpn_tokens = sum(c.body_step_count for c in cards)

    envelope = {
        "schema": "caos.env.v1.theorem_card_bundle",
        "database": "rocaos_invariants.mm",
        "database_lines": len(mm_src.splitlines()),
        "database_bytes": len(mm_bytes),
        "database_sha256": mm_sha256,
        "placeholder_count": 0,
        "total_theorems_proved": len(cards),
        "core_theorems_proved": len(CORE_THEOREM_LABELS),
        "supporting_lemmas_proved": len(cards) - len(CORE_THEOREM_LABELS),
        "total_rpn_proof_tokens": total_rpn_tokens,
        "timings_ms": {
            "mm_compile_ms": build_ms,
            "python_rpn_verifier_ms": py_verify_ms,
            "forematics_full_db_median_ms": forematics_total_ms,
            "finite_model_verify_ms": finite_report["finite_model_verify_ms"],
        },
        "finite_model_checks": finite_report,
        "wave2_finite_model_checks": wave2_report,
        "wave34_finite_model_checks": wave34_report,
        "wave64_finite_model_checks": wave64_report,
        "theorem_cards": [
            {
                "label": c.label,
                "category": c.category,
                "statement": " ".join(c.concl),
                "mandatory_f_hyps": [[tc, v] for tc, v in c.mand_f],
                "mandatory_d_pairs": [list(p) for p in sorted(c.mand_d)],
                "mandatory_e_hyps": [" ".join(e) for e in c.mand_e],
                "interface_token_count": c.iface_token_len,
                "rpn_proof_token_count": c.body_step_count,
                "proof_sha256": c.proof_sha256,
                "sealed_body_hash": c.sealed_body_hash,
                "card_sha256": c.card_hash,
                "forematics_verify_ms": per_thm_ms[c.label],
            }
            for c in cards
        ],
    }
    cards_path.write_text(json.dumps(envelope, indent=2) + "\n", encoding="ascii")

    print(
        f"[OK] Built & verified {mm_path.name} ({len(mm_src.splitlines())} lines, "
        f"{len(cards)} $p theorems, {total_rpn_tokens} RPN tokens, 0 '?' placeholders)"
    )
    print(
        f"[OK] Independent Python RPN verifier: {py_verify_ms:.3f} ms | "
        f"forematics full DB (median): {forematics_total_ms or 'not installed'} | "
        f"Finite models (F_83, F_83[i], F_65537): {finite_report['finite_model_verify_ms']} ms | "
        f"Wave 2 models: {wave2_report} | Wave 3/4 models: {wave34_report} | "
        f"Wave 6.4 models: {wave64_report}"
    )
    for c in cards:
        if c.category == "core_theorem":
            print(
                f"  - {c.label:<34s} steps={c.body_step_count:5d}  "
                f"forematics={per_thm_ms[c.label] or 'n/a'}  card={c.card_hash[:16]}..."
            )


if __name__ == "__main__":
    main()
