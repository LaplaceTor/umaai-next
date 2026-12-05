//! 栈内联的训练位人头分布（`TrainDistribution` / `TrainSlot`）
//!
//! 固定 5 个训练位，每槽最多容纳 8 个人头下标（常规上限 5 人，余量覆盖协议帧与分身占位）；
//! `0..32` 常规下标附带 32 位占位掩码，使 `contains` 退化为单周期位测试。

use std::fmt;
use std::ops::{Deref, Index, IndexMut};

/// 单个训练位的人头槽位容量（常规上限 5 人，留足协议与分身余量）
pub const TRAIN_SLOT_CAP: usize = 8;

/// 单个训练位上的人头分布（栈内联 `Copy`）
#[derive(Clone, Copy)]
pub struct TrainSlot {
    slots: [i32; TRAIN_SLOT_CAP],
    len: u8,
    /// `0..32` 常规人头下标的占位位掩码，加速 `contains`
    mask: u32,
}

impl Default for TrainSlot {
    fn default() -> Self {
        Self::new()
    }
}

impl TrainSlot {
    /// 创建空训练位槽
    #[inline]
    pub const fn new() -> Self {
        Self {
            slots: [0; TRAIN_SLOT_CAP],
            len: 0,
            mask: 0,
        }
    }

    /// 以切片视图读取当前槽内人头下标
    #[inline]
    pub fn as_slice(&self) -> &[i32] {
        &self.slots[..usize::from(self.len)]
    }

    /// 当前槽内人头数
    #[inline]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// 槽内是否无人头
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 清空槽内人头与占位掩码
    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
        self.mask = 0;
    }

    /// 追加一个人头下标；已满 [`TRAIN_SLOT_CAP`] 时忽略（不 panic）
    #[inline]
    pub fn push(&mut self, person_index: i32) {
        let len = usize::from(self.len);
        if len < TRAIN_SLOT_CAP {
            self.slots[len] = person_index;
            self.len += 1;
            if (0..32).contains(&person_index) {
                self.mask |= 1u32 << (person_index as u32);
            }
        }
    }

    /// 槽内是否包含指定人头下标（`0..32` 走位掩码，其余回退切片扫描）
    #[inline]
    pub fn contains(&self, person_index: &i32) -> bool {
        let p = *person_index;
        if (0..32).contains(&p) {
            (self.mask & (1u32 << (p as u32))) != 0
        } else {
            self.as_slice().contains(person_index)
        }
    }

    /// 按占位顺序遍历人头下标
    #[inline]
    pub fn iter(&self) -> std::slice::Iter<'_, i32> {
        self.as_slice().iter()
    }

    /// 转为 `Vec<i32>`（协议序列化 / 测试比对用）
    pub fn to_vec(&self) -> Vec<i32> {
        self.as_slice().to_vec()
    }
}

impl Deref for TrainSlot {
    type Target = [i32];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl PartialEq for TrainSlot {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for TrainSlot {}

impl PartialEq<Vec<i32>> for TrainSlot {
    #[inline]
    fn eq(&self, other: &Vec<i32>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<[i32]> for TrainSlot {
    #[inline]
    fn eq(&self, other: &[i32]) -> bool {
        self.as_slice() == other
    }
}

impl fmt::Debug for TrainSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.as_slice()).finish()
    }
}

impl<'a> IntoIterator for &'a TrainSlot {
    type Item = &'a i32;
    type IntoIter = std::slice::Iter<'a, i32>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl From<&[i32]> for TrainSlot {
    fn from(slice: &[i32]) -> Self {
        let mut slot = Self::new();
        for &p in slice {
            slot.push(p);
        }
        slot
    }
}

impl Extend<i32> for TrainSlot {
    fn extend<T: IntoIterator<Item = i32>>(&mut self, iter: T) {
        for p in iter {
            self.push(p);
        }
    }
}

impl<'a> Extend<&'a i32> for TrainSlot {
    fn extend<T: IntoIterator<Item = &'a i32>>(&mut self, iter: T) {
        for &p in iter {
            self.push(p);
        }
    }
}

impl From<Vec<i32>> for TrainSlot {
    fn from(vec: Vec<i32>) -> Self {
        Self::from(vec.as_slice())
    }
}

/// 五个训练位的完整人头分布（栈内联 `Copy`，零堆分配）
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct TrainDistribution {
    rows: [TrainSlot; 5],
}

impl Default for TrainDistribution {
    fn default() -> Self {
        Self::new()
    }
}

impl TrainDistribution {
    /// 创建 5 个空训练位
    #[inline]
    pub const fn new() -> Self {
        Self { rows: [TrainSlot::new(); 5] }
    }

    /// 训练位数量（恒为 5）
    #[inline]
    pub const fn len(&self) -> usize {
        5
    }

    /// 五个训练位是否均为空
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.rows.iter().all(TrainSlot::is_empty)
    }

    /// 清空全部 5 个训练位
    #[inline]
    pub fn clear(&mut self) {
        for row in &mut self.rows {
            row.clear();
        }
    }

    /// 按下标安全读取训练位槽
    #[inline]
    pub fn get(&self, train: usize) -> Option<&TrainSlot> {
        self.rows.get(train)
    }

    /// 按下标安全可变读取训练位槽
    #[inline]
    pub fn get_mut(&mut self, train: usize) -> Option<&mut TrainSlot> {
        self.rows.get_mut(train)
    }

    /// 不可变遍历 5 个训练位
    #[inline]
    pub fn iter(&self) -> std::slice::Iter<'_, TrainSlot> {
        self.rows.iter()
    }

    /// 可变遍历 5 个训练位
    #[inline]
    pub fn iter_mut(&mut self) -> std::slice::IterMut<'_, TrainSlot> {
        self.rows.iter_mut()
    }

    /// 从协议层的 `Vec<Vec<i32>>` 构造（超出 5 槽的部分截断，不足 5 槽补空）
    pub fn from_vecs(vecs: &[Vec<i32>]) -> Self {
        let mut dist = Self::new();
        for (dst, src) in dist.rows.iter_mut().zip(vecs.iter()) {
            for &p in src {
                dst.push(p);
            }
        }
        dist
    }

    /// 导出为 `Vec<Vec<i32>>`（协议构造 / 序列化用）
    pub fn to_vecs(&self) -> Vec<Vec<i32>> {
        self.rows.iter().map(TrainSlot::to_vec).collect()
    }
}

impl Index<usize> for TrainDistribution {
    type Output = TrainSlot;

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        &self.rows[index]
    }
}

impl IndexMut<usize> for TrainDistribution {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        &mut self.rows[index]
    }
}

impl<'a> IntoIterator for &'a TrainDistribution {
    type Item = &'a TrainSlot;
    type IntoIter = std::slice::Iter<'a, TrainSlot>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut TrainDistribution {
    type Item = &'a mut TrainSlot;
    type IntoIter = std::slice::IterMut<'a, TrainSlot>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

impl PartialEq<Vec<Vec<i32>>> for TrainDistribution {
    fn eq(&self, other: &Vec<Vec<i32>>) -> bool {
        other.len() == self.rows.len()
            && self
                .rows
                .iter()
                .zip(other.iter())
                .all(|(a, b)| a.as_slice() == b.as_slice())
    }
}

impl From<&[Vec<i32>]> for TrainDistribution {
    fn from(vecs: &[Vec<i32>]) -> Self {
        Self::from_vecs(vecs)
    }
}

impl From<Vec<Vec<i32>>> for TrainDistribution {
    fn from(vecs: Vec<Vec<i32>>) -> Self {
        Self::from_vecs(&vecs)
    }
}

impl fmt::Debug for TrainDistribution {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.rows).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn train_slot_mask_and_fallback() {
        let mut slot = TrainSlot::new();
        slot.push(0);
        slot.push(5);
        slot.push(31);
        slot.push(-1);
        slot.push(40);
        assert_eq!(slot.len(), 5);
        assert!(slot.contains(&0));
        assert!(slot.contains(&5));
        assert!(slot.contains(&31));
        assert!(slot.contains(&-1));
        assert!(slot.contains(&40));
        assert!(!slot.contains(&1));
        assert!(!slot.contains(&32));
        slot.clear();
        assert!(slot.is_empty());
        assert!(!slot.contains(&0));
    }

    #[test]
    fn train_distribution_roundtrip_vecs() {
        let raw = vec![vec![0, 2], vec![], vec![1, 3, 4], vec![5], vec![-1]];
        let dist = TrainDistribution::from_vecs(&raw);
        assert_eq!(dist, raw);
        assert_eq!(dist.to_vecs(), raw);
    }
}
