// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

use codex_extension_api::ExtensionRegistryBuilder;

/// 在 Codex 构造扩展注册表时保留 CM 接入点，M1 在这里登记已加载的扩展。
pub fn append<C: Send + Sync + 'static>(_builder: &mut ExtensionRegistryBuilder<C>) {}
