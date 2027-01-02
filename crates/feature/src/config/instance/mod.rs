//! 实例级配置文档（`sl.json`）。
//!
//! `sl.json` 是实例的权威配置，跟随服务器目录移动；本模块提供文档模型、
//! schema 版本门禁与基于 `ConfigFile` 的锁内读写。

mod discovery;
mod document;
mod error;
mod legacy;
mod trust;

pub use discovery::{
    DiscoveredInstance, DiscoveryOrigin, DiscoveryProblem, DiscoveryReport, dir_key, discover,
    probe_dir,
};
pub use document::{
    CURRENT_SCHEMA_VERSION, CoreSpec, DOCUMENT_FILE_NAME, DocumentStore, InstanceDocument,
    MemorySpec, StartupSpec,
};
pub use error::DocumentError;
pub use legacy::{
    LEGACY_APP_DIR_NAME, LEGACY_SERVERS_FILE_NAME, LegacyConfigError, LegacyMappingError,
    LegacyServerInstance, LegacyServers, MappedLegacyServer, document_path_is_occupied,
    has_document, legacy_servers_candidates, legacy_servers_path, read_legacy_servers,
};
pub use trust::{
    ClassifiedInstance, ClassifiedProblem, TrustReport, TrustState, apply_ignore_dir,
    apply_register_extra_dir, apply_trust, apply_trust_and_unignore, apply_unignore_dir,
    apply_unregister_extra_dir, apply_untrust, apply_unverified_trust, apply_verified_trust,
    classify, ignore_dir, orphan_trusted_ids, register_extra_dir, trust_and_unignore,
    trust_instance, unignore_dir, unregister_extra_dir, untrust_instance,
};
