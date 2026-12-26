//! 基于连续内存排序索引的森林关系校验、确定性排序与显式栈后序组装。

use super::{TreeBuildError, TreeNode};

/// 校验阶段缓存的记录元数据；原始记录直接保存在 `Option<T>` 槽位中以便原地取走。
struct IndexedNode<T, Id, Sort> {
    /// 原始记录槽位；校验通过后在后序组装阶段原地 `.take()` 移入输出树节点，避免二次分配。
    item: Option<T>,
    /// 原始父 ID；`None` 表示根节点，建立邻接表时原地取走并释放。
    parent_id: Option<Id>,
    /// 调用方提供的同级排序值，使用其 `Ord` 升序关系。
    sort_order: Sort,
    /// 节点 ID 在有序索引中的名次，排序值相等时作为确定性次关键字而无需克隆 ID。
    id_rank: usize,
}

/// 将拥有型平铺记录构建为完整森林，并按排序值、ID 升序排列每组同级节点。
///
/// `id`、`parent_id` 和 `sort_order` 从记录提取节点标识、可选父标识和排序值；每个提取函数
/// 对每条记录至多调用一次。ID 和排序值仅需实现 `Ord`，无需 `Copy` 或 `Clone`。
/// 原始记录移入输出节点，`None` 父 ID 表示根节点，根深度为 1。
///
/// 空输入总是返回空森林，包括 `max_depth == 0`；非空输入且上限为零时立即返回
/// [`TreeBuildError::DepthExceeded`]，不调用提取函数。其他输入拒绝重复 ID、缺失父节点、
/// 自环、独立环和超深节点，绝不静默丢弃不可达记录；同时存在多类错误时不承诺报告顺序。
///
/// 内部使用连续 `Vec<(Id, usize)>` 配合 `sort_unstable_by` 与 `binary_search_by` 构建索引，
/// 相比树形映射减少分散堆分配并提升缓存局部性，时间复杂度 `O(n log n)`，辅助空间 `O(n)`。
///
/// # 示例
///
/// ```rust
/// use axutils_core::tree::{self, TreeBuildError};
///
/// let records = vec![(3, Some(1), 0), (2, Some(1), 0), (1, None, 0)];
/// let forest = tree::build_forest(records, 2, |row| row.0, |row| row.1, |row| row.2)?;
/// assert_eq!(forest[0].item.0, 1);
/// assert_eq!(forest[0].children[0].item.0, 2);
/// assert_eq!(forest[0].children[1].item.0, 3);
/// # Ok::<(), TreeBuildError>(())
/// ```
pub fn build_forest<T, Id: Ord, Sort: Ord>(
    items: Vec<T>,
    max_depth: usize,
    mut id: impl FnMut(&T) -> Id,
    mut parent_id: impl FnMut(&T) -> Option<Id>,
    mut sort_order: impl FnMut(&T) -> Sort,
) -> Result<Vec<TreeNode<T>>, TreeBuildError> {
    // 空集合没有节点深度；非空零上限在提取元数据前直接失败。
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if max_depth == 0 {
        return Err(TreeBuildError::DepthExceeded);
    }

    // 一次性预分配连续索引与节点表，避免 BTreeMap 节点碎片化分配。
    let count = items.len();
    let mut id_index: Vec<(Id, usize)> = Vec::with_capacity(count);
    let mut nodes: Vec<IndexedNode<T, Id, Sort>> = Vec::with_capacity(count);
    for (index, item) in items.into_iter().enumerate() {
        let node_id = id(&item);
        let parent = parent_id(&item);
        let order = sort_order(&item);
        id_index.push((node_id, index));
        nodes.push(IndexedNode {
            item: Some(item),
            parent_id: parent,
            sort_order: order,
            id_rank: 0,
        });
    }

    // 按 ID 原地不稳定排序后线性扫描相邻项：同时完成重复 ID 检测与确定性 ID 名次写入。
    id_index.sort_unstable_by(|left, right| left.0.cmp(&right.0));
    for (rank, entry) in id_index.iter().enumerate() {
        if rank > 0 && id_index[rank - 1].0 == entry.0 {
            return Err(TreeBuildError::DuplicateId);
        }
        nodes[entry.1].id_rank = rank;
    }

    // 通过二分查找将父 ID 映射为连续下标并建立邻接表；每个非根节点恰有一个父节点。
    let mut children = vec![Vec::new(); count];
    let mut roots = Vec::new();
    for (index, node) in nodes.iter_mut().enumerate() {
        match node.parent_id.take() {
            Some(parent) => {
                let pos = id_index
                    .binary_search_by(|(candidate, _)| candidate.cmp(&parent))
                    .map_err(|_| TreeBuildError::MissingParent)?;
                let parent_index = id_index[pos].1;
                children[parent_index].push(index);
            }
            None => roots.push(index),
        }
    }
    drop(id_index);

    // 根节点与所有孩子集合共用同一排序规则，输出顺序不依赖输入记录的原始排列。
    for siblings in children.iter_mut().chain([&mut roots]) {
        siblings.sort_unstable_by(|&left, &right| {
            nodes[left]
                .sort_order
                .cmp(&nodes[right].sort_order)
                .then_with(|| nodes[left].id_rank.cmp(&nodes[right].id_rank))
        });
    }

    // 单父节点图中，环所在部分无法从根到达；显式栈遍历同时验证最大深度与无环完整性。
    let mut stack: Vec<_> = roots.iter().rev().map(|&index| (index, false, 1)).collect();
    let mut postorder = Vec::with_capacity(count);
    while let Some((index, expanded, depth)) = stack.pop() {
        if expanded {
            postorder.push(index);
            continue;
        }
        stack.push((index, true, depth));
        if !children[index].is_empty() {
            // 仅当存在子节点时校验深度，先比较再递增以避免 usize 溢出。
            if depth == max_depth {
                return Err(TreeBuildError::DepthExceeded);
            }
            stack.extend(
                children[index]
                    .iter()
                    .rev()
                    .map(|&child| (child, false, depth + 1)),
            );
        }
    }
    if postorder.len() != count {
        return Err(TreeBuildError::Cycle);
    }

    // 校验通过后按后序原地 .take() 移出原始记录并组装子树，省去中间 records 向量分配。
    let mut built: Vec<Option<TreeNode<T>>> = (0..count).map(|_| None).collect();
    for index in postorder {
        let descendants = children[index]
            .iter()
            .map(|&child| {
                built[child]
                    .take()
                    .expect("后序组装时子树已完成且仅取走一次")
            })
            .collect();
        built[index] = Some(TreeNode {
            item: nodes[index]
                .item
                .take()
                .expect("后序序列中每条记录恰好出现一次"),
            children: descendants,
        });
    }

    // 按已排序的根序列取走全部完整树。
    Ok(roots
        .into_iter()
        .map(|index| built[index].take().expect("每个根节点恰好保留一棵完整树"))
        .collect())
}
