//! 紧凑有序的事件触发计数表（`EventCounts`）
//!
//! 单局内触发的不同事件 ID 通常不超过 48 个：常规路径在栈内联定长有序数组中完成
//! 二分查找与克隆，零堆分配；超过 48 个不同事件 ID 时平滑迁移至有序 `Box<Vec<(u32, u32)>>`。

use std::fmt;

/// 栈内联有序数组容量
const INLINE_CAP: usize = 48;

/// 已触发事件 ID 与次数映射
#[derive(Clone)]
pub struct EventCounts {
    inline: [(u32, u32); INLINE_CAP],
    len: u8,
    overflow: Vec<(u32, u32)>,
}

impl Default for EventCounts {
    fn default() -> Self {
        Self::new()
    }
}

impl EventCounts {
    /// 创建空的事件计数表
    #[inline]
    pub const fn new() -> Self {
        Self {
            inline: [(0, 0); INLINE_CAP],
            len: 0,
            overflow: Vec::new(),
        }
    }

    /// 读取底层有序切片
    #[inline]
    fn as_slice(&self) -> &[(u32, u32)] {
        if self.overflow.is_empty() {
            &self.inline[..usize::from(self.len)]
        } else {
            self.overflow.as_slice()
        }
    }

    /// 不同事件 ID 数量
    #[inline]
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    /// 是否尚未记录任何事件
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 按事件 ID 查询触发次数引用（未触发返回 `None`）
    #[inline]
    pub fn get(&self, id: &u32) -> Option<&u32> {
        let slice = self.as_slice();
        let idx = slice.binary_search_by_key(id, |&(k, _)| k).ok()?;
        Some(&slice[idx].1)
    }

    /// 按事件 ID 查询触发次数（未触发返回 `0`）
    #[inline]
    pub fn count(&self, id: u32) -> u32 {
        self.get(&id).copied().unwrap_or(0)
    }

    /// 为指定事件 ID 累加 `delta` 次，返回更新后的次数
    pub fn add(&mut self, id: u32, delta: u32) -> u32 {
        if !self.overflow.is_empty() {
            return match self.overflow.binary_search_by_key(&id, |&(k, _)| k) {
                Ok(idx) => {
                    self.overflow[idx].1 += delta;
                    self.overflow[idx].1
                }
                Err(pos) => {
                    self.overflow.insert(pos, (id, delta));
                    delta
                }
            };
        }
        let len = usize::from(self.len);
        match self.inline[..len].binary_search_by_key(&id, |&(k, _)| k) {
            Ok(idx) => {
                self.inline[idx].1 += delta;
                self.inline[idx].1
            }
            Err(pos) => {
                if len < INLINE_CAP {
                    self.inline.copy_within(pos..len, pos + 1);
                    self.inline[pos] = (id, delta);
                    self.len += 1;
                    delta
                } else {
                    let mut vec = Vec::with_capacity(INLINE_CAP + 8);
                    vec.extend_from_slice(&self.inline[..pos]);
                    vec.push((id, delta));
                    vec.extend_from_slice(&self.inline[pos..len]);
                    self.len = 0;
                    self.overflow = vec;
                    delta
                }
            }
        }
    }

    /// 指定事件 ID 触发次数加 1，返回更新后的次数
    #[inline]
    pub fn increment(&mut self, id: u32) -> u32 {
        self.add(id, 1)
    }

    /// 按事件 ID 升序遍历 `(id, count)`
    #[inline]
    pub fn iter(&self) -> std::slice::Iter<'_, (u32, u32)> {
        self.as_slice().iter()
    }
}

impl PartialEq for EventCounts {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for EventCounts {}

impl fmt::Debug for EventCounts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.as_slice().iter().map(|&(k, v)| (k, v)))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_counts_inline_and_overflow() {
        let mut counts = EventCounts::new();
        assert!(counts.is_empty());
        assert_eq!(counts.get(&8001), None);
        assert_eq!(counts.increment(8002), 1);
        assert_eq!(counts.increment(8001), 1);
        assert_eq!(counts.add(8002, 2), 3);
        assert_eq!(counts.get(&8001), Some(&1));
        assert_eq!(counts.get(&8002), Some(&3));
        assert_eq!(counts.len(), 2);

        // 超过 INLINE_CAP 触发平滑迁移至 overflow
        for id in 1000..(1000 + INLINE_CAP as u32 + 5) {
            counts.increment(id);
        }
        assert_eq!(counts.len(), INLINE_CAP + 7);
        assert_eq!(counts.count(8002), 3);
        assert_eq!(counts.count(1000 + INLINE_CAP as u32 + 4), 1);
    }
}
