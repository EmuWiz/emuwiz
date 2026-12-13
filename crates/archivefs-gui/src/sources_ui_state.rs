use std::path::PathBuf;

use crate::catalogue_health_ui::{RowCheckState, SourcesRebindDialogState};
use crate::dat_authority_dashboard::DashboardState;
use crate::dat_sources_page::{DatSourcesPageState, DatSourcesPageUi};
use crate::identity_providers_page::IdentityProvidersPageState;
use crate::media_sets_page::MediaSetsPageState;
use crate::platform_source_actions::{RunningSourceAction, SourcesLastScan};
use crate::source_controller::{
    SourcesAddDialogState, SourcesRemoveDialogState, SourcesRoleDialogState,
};
use crate::sources_page::MountRootFeedback;
use crate::{ScanPersistSummary, cheat_sources_page};

/// UI/session state for the Sources, DAT, and source-adjacent media surfaces.
/// Source persistence and scan execution remain owned by their existing
/// controllers; this bundle only owns state retained by the application.
#[derive(Default)]
pub(crate) struct SourcesUiState {
    pub(crate) cheat_sources_page: Option<cheat_sources_page::CheatSourcesPageState>,
    pub(crate) cheat_sources_ui: cheat_sources_page::CheatSourcesPageUi,
    pub(crate) dat_sources_page: Option<DatSourcesPageState>,
    pub(crate) dat_sources_ui: DatSourcesPageUi,
    pub(crate) media_sets_page: MediaSetsPageState,
    pub(crate) quick_rename_mode: bool,
    /// A readiness card or the Identify chip asked for the guided arcade
    /// step; the Check page runs it once its catalogue list is loaded.
    pub(crate) arcade_setup_requested: bool,
    pub(crate) source_action: Option<RunningSourceAction>,
    pub(crate) mount_root_draft: Option<PathBuf>,
    pub(crate) mount_root_feedback: Option<MountRootFeedback>,
    pub(crate) sources_add_dialog: Option<SourcesAddDialogState>,
    pub(crate) sources_remove_dialog: Option<SourcesRemoveDialogState>,
    pub(crate) sources_role_dialog: Option<SourcesRoleDialogState>,
    pub(crate) sources_rebind_dialog: Option<SourcesRebindDialogState>,
    pub(crate) catalogue_row_check: RowCheckState,
    pub(crate) dat_authority: DashboardState,
    pub(crate) dat_duel: crate::dat_duel_panel::DatDuelPanel,
    pub(crate) identity_providers: IdentityProvidersPageState,
    pub(crate) pending_source_scan_summary: Option<ScanPersistSummary>,
    pub(crate) sources_last_scan: Option<SourcesLastScan>,
    pub(crate) gamer_view_pending_first_scan: Option<PathBuf>,
}
