# C ABI

The canonical C ABI guide is maintained in the [OpenJOC documentation site](site/reference/c-abi.md).

The ABI is `1.8-experimental`; the versioned interface uses opaque handles,
bounded stream decoding, opt-in source-position observation, and an explicit opt-in
pull surface for device-independent 3DoF listener orientation. See the canonical guide for
threading, ownership, limits, and evidence boundaries.

For native integration, download the matching standalone `openjoc-sdk-*`
release archive. Ordinary CLI archives no longer duplicate the SDK.

This repository path is retained as a short compatibility pointer for existing links.
