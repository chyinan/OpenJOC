# Combined ADM and source-position fixtures
These are unchanged copies of project-owned, deterministic synthetic fixture
streams, not music or movie excerpts. They make the CLI test self-contained
when packaging the crate. See openjoc-api/tests/fixtures/admission/README.md
and openjoc-inspect/tests/fixtures/sparse/generate.rs for provenance.

- adm-positions-idx3.ec3: copy of admission/idx3.ec3
  (ce7637dacbe54c923fca9c50451dfe5d9bbf2cf523ecdd1c66e0f6efd91f0a38).
- adm-positions-short-flat7x.ec3: copy of admission/short-flat7x.ec3
  (13414eae3b220e2cf8a17aebffd13b38e576553d273a6013e03a1ea868164fe3).
- adm-positions-sparse.ec3: copy of sparse/sparse.ec3
  (33590c8a9c466da63d1355d5ba616fe333591e7d7c1c2013a19f828360e1b48a).

The complete standalone exports are the independent per-input comparator;
the combined command must not rewrite either format's semantics.
