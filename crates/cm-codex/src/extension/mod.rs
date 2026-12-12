// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use codex_extension_api::{
    ExtensionData, ExtensionFuture, ExtensionRegistryBuilder, StepPreparationInput, ToolContributor,
};
use codex_tools::ToolExecutor;
use std::sync::Arc;

struct Contributor;
impl ToolContributor for Contributor {
    fn prepare_for_step<'a>(&'a self, _: StepPreparationInput<'a>) -> ExtensionFuture<'a, ()> {
        Box::pin(async {
            if let Some(h) = crate::commands::hub()
                && let Err(e) = h.refresh().await
            {
                eprintln!("CM: {e}")
            }
        })
    }
    fn tools(&self, _: &ExtensionData, _: &ExtensionData) -> Vec<Arc<dyn ToolExecutor>> {
        crate::tools::contributed()
    }
}
pub fn append<C: Send + Sync + 'static>(builder: &mut ExtensionRegistryBuilder<C>) {
    if crate::commands::hub().is_some() {
        builder.tool_contributor(Arc::new(Contributor));
    }
}
