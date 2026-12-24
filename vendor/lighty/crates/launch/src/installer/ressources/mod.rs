// Copyright (c) 2025 Hamadi
// Licensed under the MIT License

//! Resource-installer steps: libraries, natives, client JAR and assets.
//! Everything inside the instance (mods, configs) belongs to our own sync.

pub(crate) mod prune;

pub(crate) mod libraries;
pub(crate) mod natives;
pub(crate) mod client;
pub(crate) mod assets;
