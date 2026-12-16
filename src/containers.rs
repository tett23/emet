//! Persistent balanced binary trees (`AvlMapNode`, `AvlSetNode`, `AvlSeqNode`) and
//! `GraphData` for Emet's `containers` standard library modules (ADR 0085).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

/// Persistent AVL-balanced key-value map node.
#[derive(Debug, Clone)]
pub enum AvlMapNode<K, V> {
    Tip,
    Bin {
        size: usize,
        height: u8,
        key: K,
        val: V,
        left: Rc<AvlMapNode<K, V>>,
        right: Rc<AvlMapNode<K, V>>,
    },
}

impl<K: Clone, V: Clone> AvlMapNode<K, V> {
    #[must_use]
    pub fn empty() -> Rc<Self> {
        Rc::new(Self::Tip)
    }

    #[must_use]
    pub fn singleton(key: K, val: V) -> Rc<Self> {
        Self::make_bin(key, val, Self::empty(), Self::empty())
    }

    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Tip => 0,
            Self::Bin { size, .. } => *size,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn height(&self) -> u8 {
        match self {
            Self::Tip => 0,
            Self::Bin { height, .. } => *height,
        }
    }

    fn make_bin(key: K, val: V, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        let size = 1 + left.len() + right.len();
        let height = 1 + left.height().max(right.height());
        Rc::new(Self::Bin {
            size,
            height,
            key,
            val,
            left,
            right,
        })
    }

    fn rot_right(key: K, val: V, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        match left.as_ref() {
            Self::Bin {
                key: lk,
                val: lv,
                left: ll,
                right: lr,
                ..
            } => {
                let new_r = Self::make_bin(key, val, Rc::clone(lr), right);
                Self::make_bin(lk.clone(), lv.clone(), Rc::clone(ll), new_r)
            }
            Self::Tip => Self::make_bin(key, val, left, right),
        }
    }

    fn rot_left(key: K, val: V, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        match right.as_ref() {
            Self::Bin {
                key: rk,
                val: rv,
                left: rl,
                right: rr,
                ..
            } => {
                let new_l = Self::make_bin(key, val, left, Rc::clone(rl));
                Self::make_bin(rk.clone(), rv.clone(), new_l, Rc::clone(rr))
            }
            Self::Tip => Self::make_bin(key, val, left, right),
        }
    }

    fn balance(key: K, val: V, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        let hl = left.height();
        let hr = right.height();
        if hl > hr + 1 {
            if let Self::Bin {
                key: lk,
                val: lv,
                left: ll,
                right: lr,
                ..
            } = left.as_ref()
                && lr.height() > ll.height()
            {
                let new_l = Self::rot_left(lk.clone(), lv.clone(), Rc::clone(ll), Rc::clone(lr));
                return Self::rot_right(key, val, new_l, right);
            }
            Self::rot_right(key, val, left, right)
        } else if hr > hl + 1 {
            if let Self::Bin {
                key: rk,
                val: rv,
                left: rl,
                right: rr,
                ..
            } = right.as_ref()
                && rl.height() > rr.height()
            {
                let new_r = Self::rot_right(rk.clone(), rv.clone(), Rc::clone(rl), Rc::clone(rr));
                return Self::rot_left(key, val, left, new_r);
            }
            Self::rot_left(key, val, left, right)
        } else {
            Self::make_bin(key, val, left, right)
        }
    }

    pub fn lookup<E>(
        node: &Rc<Self>,
        key: &K,
        cmp: &mut impl FnMut(&K, &K) -> Result<Ordering, E>,
    ) -> Result<Option<V>, E> {
        let mut cur = node;
        while let Self::Bin {
            key: k,
            val: v,
            left,
            right,
            ..
        } = cur.as_ref()
        {
            match cmp(key, k)? {
                Ordering::Less => cur = left,
                Ordering::Greater => cur = right,
                Ordering::Equal => return Ok(Some(v.clone())),
            }
        }
        Ok(None)
    }

    pub fn insert<E>(
        node: &Rc<Self>,
        key: K,
        val: V,
        cmp: &mut impl FnMut(&K, &K) -> Result<Ordering, E>,
    ) -> Result<Rc<Self>, E> {
        match node.as_ref() {
            Self::Tip => Ok(Self::singleton(key, val)),
            Self::Bin {
                key: k,
                val: v,
                left,
                right,
                ..
            } => match cmp(&key, k)? {
                Ordering::Less => {
                    let nl = Self::insert(left, key, val, cmp)?;
                    Ok(Self::balance(k.clone(), v.clone(), nl, Rc::clone(right)))
                }
                Ordering::Greater => {
                    let nr = Self::insert(right, key, val, cmp)?;
                    Ok(Self::balance(k.clone(), v.clone(), Rc::clone(left), nr))
                }
                Ordering::Equal => Ok(Self::make_bin(key, val, Rc::clone(left), Rc::clone(right))),
            },
        }
    }

    fn delete_min(node: &Rc<Self>) -> (K, V, Rc<Self>) {
        match node.as_ref() {
            Self::Bin {
                key,
                val,
                left,
                right,
                ..
            } => {
                if left.is_empty() {
                    (key.clone(), val.clone(), Rc::clone(right))
                } else {
                    let (mk, mv, nl) = Self::delete_min(left);
                    (
                        mk,
                        mv,
                        Self::balance(key.clone(), val.clone(), nl, Rc::clone(right)),
                    )
                }
            }
            Self::Tip => unreachable!("delete_min on empty tree"),
        }
    }

    fn glue(left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        if left.is_empty() {
            return right;
        }
        if right.is_empty() {
            return left;
        }
        let (mk, mv, nr) = Self::delete_min(&right);
        Self::balance(mk, mv, left, nr)
    }

    pub fn delete<E>(
        node: &Rc<Self>,
        key: &K,
        cmp: &mut impl FnMut(&K, &K) -> Result<Ordering, E>,
    ) -> Result<Rc<Self>, E> {
        match node.as_ref() {
            Self::Tip => Ok(Self::empty()),
            Self::Bin {
                key: k,
                val: v,
                left,
                right,
                ..
            } => match cmp(key, k)? {
                Ordering::Less => {
                    let nl = Self::delete(left, key, cmp)?;
                    Ok(Self::balance(k.clone(), v.clone(), nl, Rc::clone(right)))
                }
                Ordering::Greater => {
                    let nr = Self::delete(right, key, cmp)?;
                    Ok(Self::balance(k.clone(), v.clone(), Rc::clone(left), nr))
                }
                Ordering::Equal => Ok(Self::glue(Rc::clone(left), Rc::clone(right))),
            },
        }
    }

    #[must_use]
    pub fn lookup_min(node: &Rc<Self>) -> Option<(K, V)> {
        let mut cur = node;
        while let Self::Bin { key, val, left, .. } = cur.as_ref() {
            if left.is_empty() {
                return Some((key.clone(), val.clone()));
            }
            cur = left;
        }
        None
    }

    #[must_use]
    pub fn lookup_max(node: &Rc<Self>) -> Option<(K, V)> {
        let mut cur = node;
        while let Self::Bin {
            key, val, right, ..
        } = cur.as_ref()
        {
            if right.is_empty() {
                return Some((key.clone(), val.clone()));
            }
            cur = right;
        }
        None
    }

    pub fn collect_into(&self, out: &mut Vec<(K, V)>) {
        if let Self::Bin {
            key,
            val,
            left,
            right,
            ..
        } = self
        {
            left.collect_into(out);
            out.push((key.clone(), val.clone()));
            right.collect_into(out);
        }
    }

    #[must_use]
    pub fn to_vec(&self) -> Vec<(K, V)> {
        let mut out = Vec::with_capacity(self.len());
        self.collect_into(&mut out);
        out
    }

    pub fn from_sorted_slice(slice: &[(K, V)]) -> Rc<Self> {
        if slice.is_empty() {
            return Self::empty();
        }
        let mid = slice.len() / 2;
        let left = Self::from_sorted_slice(&slice[..mid]);
        let right = Self::from_sorted_slice(&slice[mid + 1..]);
        Self::make_bin(slice[mid].0.clone(), slice[mid].1.clone(), left, right)
    }
}

/// Persistent AVL-balanced set node.
#[derive(Debug, Clone)]
pub enum AvlSetNode<K> {
    Tip,
    Bin {
        size: usize,
        height: u8,
        elem: K,
        left: Rc<AvlSetNode<K>>,
        right: Rc<AvlSetNode<K>>,
    },
}

impl<K: Clone> AvlSetNode<K> {
    #[must_use]
    pub fn empty() -> Rc<Self> {
        Rc::new(Self::Tip)
    }

    #[must_use]
    pub fn singleton(elem: K) -> Rc<Self> {
        Self::make_bin(elem, Self::empty(), Self::empty())
    }

    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Tip => 0,
            Self::Bin { size, .. } => *size,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn height(&self) -> u8 {
        match self {
            Self::Tip => 0,
            Self::Bin { height, .. } => *height,
        }
    }

    fn make_bin(elem: K, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        let size = 1 + left.len() + right.len();
        let height = 1 + left.height().max(right.height());
        Rc::new(Self::Bin {
            size,
            height,
            elem,
            left,
            right,
        })
    }

    fn rot_right(elem: K, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        match left.as_ref() {
            Self::Bin {
                elem: le,
                left: ll,
                right: lr,
                ..
            } => {
                let new_r = Self::make_bin(elem, Rc::clone(lr), right);
                Self::make_bin(le.clone(), Rc::clone(ll), new_r)
            }
            Self::Tip => Self::make_bin(elem, left, right),
        }
    }

    fn rot_left(elem: K, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        match right.as_ref() {
            Self::Bin {
                elem: re,
                left: rl,
                right: rr,
                ..
            } => {
                let new_l = Self::make_bin(elem, left, Rc::clone(rl));
                Self::make_bin(re.clone(), new_l, Rc::clone(rr))
            }
            Self::Tip => Self::make_bin(elem, left, right),
        }
    }

    fn balance(elem: K, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        let hl = left.height();
        let hr = right.height();
        if hl > hr + 1 {
            if let Self::Bin {
                elem: le,
                left: ll,
                right: lr,
                ..
            } = left.as_ref()
                && lr.height() > ll.height()
            {
                let new_l = Self::rot_left(le.clone(), Rc::clone(ll), Rc::clone(lr));
                return Self::rot_right(elem, new_l, right);
            }
            Self::rot_right(elem, left, right)
        } else if hr > hl + 1 {
            if let Self::Bin {
                elem: re,
                left: rl,
                right: rr,
                ..
            } = right.as_ref()
                && rl.height() > rr.height()
            {
                let new_r = Self::rot_right(re.clone(), Rc::clone(rl), Rc::clone(rr));
                return Self::rot_left(elem, left, new_r);
            }
            Self::rot_left(elem, left, right)
        } else {
            Self::make_bin(elem, left, right)
        }
    }

    pub fn member<E>(
        node: &Rc<Self>,
        elem: &K,
        cmp: &mut impl FnMut(&K, &K) -> Result<Ordering, E>,
    ) -> Result<bool, E> {
        let mut cur = node;
        while let Self::Bin {
            elem: e,
            left,
            right,
            ..
        } = cur.as_ref()
        {
            match cmp(elem, e)? {
                Ordering::Less => cur = left,
                Ordering::Greater => cur = right,
                Ordering::Equal => return Ok(true),
            }
        }
        Ok(false)
    }

    pub fn insert<E>(
        node: &Rc<Self>,
        elem: K,
        cmp: &mut impl FnMut(&K, &K) -> Result<Ordering, E>,
    ) -> Result<Rc<Self>, E> {
        match node.as_ref() {
            Self::Tip => Ok(Self::singleton(elem)),
            Self::Bin {
                elem: e,
                left,
                right,
                ..
            } => match cmp(&elem, e)? {
                Ordering::Less => {
                    let nl = Self::insert(left, elem, cmp)?;
                    Ok(Self::balance(e.clone(), nl, Rc::clone(right)))
                }
                Ordering::Greater => {
                    let nr = Self::insert(right, elem, cmp)?;
                    Ok(Self::balance(e.clone(), Rc::clone(left), nr))
                }
                Ordering::Equal => Ok(Rc::clone(node)),
            },
        }
    }

    fn delete_min(node: &Rc<Self>) -> (K, Rc<Self>) {
        match node.as_ref() {
            Self::Bin {
                elem, left, right, ..
            } => {
                if left.is_empty() {
                    (elem.clone(), Rc::clone(right))
                } else {
                    let (me, nl) = Self::delete_min(left);
                    (me, Self::balance(elem.clone(), nl, Rc::clone(right)))
                }
            }
            Self::Tip => unreachable!("delete_min on empty set"),
        }
    }

    fn glue(left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        if left.is_empty() {
            return right;
        }
        if right.is_empty() {
            return left;
        }
        let (me, nr) = Self::delete_min(&right);
        Self::balance(me, left, nr)
    }

    pub fn delete<E>(
        node: &Rc<Self>,
        elem: &K,
        cmp: &mut impl FnMut(&K, &K) -> Result<Ordering, E>,
    ) -> Result<Rc<Self>, E> {
        match node.as_ref() {
            Self::Tip => Ok(Self::empty()),
            Self::Bin {
                elem: e,
                left,
                right,
                ..
            } => match cmp(elem, e)? {
                Ordering::Less => {
                    let nl = Self::delete(left, elem, cmp)?;
                    Ok(Self::balance(e.clone(), nl, Rc::clone(right)))
                }
                Ordering::Greater => {
                    let nr = Self::delete(right, elem, cmp)?;
                    Ok(Self::balance(e.clone(), Rc::clone(left), nr))
                }
                Ordering::Equal => Ok(Self::glue(Rc::clone(left), Rc::clone(right))),
            },
        }
    }

    #[must_use]
    pub fn lookup_min(node: &Rc<Self>) -> Option<K> {
        let mut cur = node;
        while let Self::Bin { elem, left, .. } = cur.as_ref() {
            if left.is_empty() {
                return Some(elem.clone());
            }
            cur = left;
        }
        None
    }

    #[must_use]
    pub fn lookup_max(node: &Rc<Self>) -> Option<K> {
        let mut cur = node;
        while let Self::Bin { elem, right, .. } = cur.as_ref() {
            if right.is_empty() {
                return Some(elem.clone());
            }
            cur = right;
        }
        None
    }

    pub fn collect_into(&self, out: &mut Vec<K>) {
        if let Self::Bin {
            elem, left, right, ..
        } = self
        {
            left.collect_into(out);
            out.push(elem.clone());
            right.collect_into(out);
        }
    }

    #[must_use]
    pub fn to_vec(&self) -> Vec<K> {
        let mut out = Vec::with_capacity(self.len());
        self.collect_into(&mut out);
        out
    }

    pub fn from_sorted_slice(slice: &[K]) -> Rc<Self> {
        if slice.is_empty() {
            return Self::empty();
        }
        let mid = slice.len() / 2;
        let left = Self::from_sorted_slice(&slice[..mid]);
        let right = Self::from_sorted_slice(&slice[mid + 1..]);
        Self::make_bin(slice[mid].clone(), left, right)
    }
}

/// Persistent order-statistic AVL sequence node (`Data.Sequence.Seq`).
#[derive(Debug, Clone)]
pub enum AvlSeqNode<V> {
    Tip,
    Bin {
        size: usize,
        height: u8,
        val: V,
        left: Rc<AvlSeqNode<V>>,
        right: Rc<AvlSeqNode<V>>,
    },
}

impl<V: Clone> AvlSeqNode<V> {
    #[must_use]
    pub fn empty() -> Rc<Self> {
        Rc::new(Self::Tip)
    }

    #[must_use]
    pub fn singleton(val: V) -> Rc<Self> {
        Self::make_bin(val, Self::empty(), Self::empty())
    }

    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Tip => 0,
            Self::Bin { size, .. } => *size,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn height(&self) -> u8 {
        match self {
            Self::Tip => 0,
            Self::Bin { height, .. } => *height,
        }
    }

    fn make_bin(val: V, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        let size = 1 + left.len() + right.len();
        let height = 1 + left.height().max(right.height());
        Rc::new(Self::Bin {
            size,
            height,
            val,
            left,
            right,
        })
    }

    fn rot_right(val: V, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        match left.as_ref() {
            Self::Bin {
                val: lv,
                left: ll,
                right: lr,
                ..
            } => {
                let new_r = Self::make_bin(val, Rc::clone(lr), right);
                Self::make_bin(lv.clone(), Rc::clone(ll), new_r)
            }
            Self::Tip => Self::make_bin(val, left, right),
        }
    }

    fn rot_left(val: V, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        match right.as_ref() {
            Self::Bin {
                val: rv,
                left: rl,
                right: rr,
                ..
            } => {
                let new_l = Self::make_bin(val, left, Rc::clone(rl));
                Self::make_bin(rv.clone(), new_l, Rc::clone(rr))
            }
            Self::Tip => Self::make_bin(val, left, right),
        }
    }

    fn balance(val: V, left: Rc<Self>, right: Rc<Self>) -> Rc<Self> {
        let hl = left.height();
        let hr = right.height();
        if hl > hr + 1 {
            if let Self::Bin {
                val: lv,
                left: ll,
                right: lr,
                ..
            } = left.as_ref()
                && lr.height() > ll.height()
            {
                let new_l = Self::rot_left(lv.clone(), Rc::clone(ll), Rc::clone(lr));
                return Self::rot_right(val, new_l, right);
            }
            Self::rot_right(val, left, right)
        } else if hr > hl + 1 {
            if let Self::Bin {
                val: rv,
                left: rl,
                right: rr,
                ..
            } = right.as_ref()
                && rl.height() > rr.height()
            {
                let new_r = Self::rot_right(rv.clone(), Rc::clone(rl), Rc::clone(rr));
                return Self::rot_left(val, left, new_r);
            }
            Self::rot_left(val, left, right)
        } else {
            Self::make_bin(val, left, right)
        }
    }

    fn join(left: Rc<Self>, val: V, right: Rc<Self>) -> Rc<Self> {
        let hl = left.height();
        let hr = right.height();
        if hl > hr + 1
            && let Self::Bin {
                val: lv,
                left: ll,
                right: lr,
                ..
            } = left.as_ref()
        {
            let new_r = Self::join(Rc::clone(lr), val, right);
            return Self::balance(lv.clone(), Rc::clone(ll), new_r);
        }
        if hr > hl + 1
            && let Self::Bin {
                val: rv,
                left: rl,
                right: rr,
                ..
            } = right.as_ref()
        {
            let new_l = Self::join(left, val, Rc::clone(rl));
            return Self::balance(rv.clone(), new_l, Rc::clone(rr));
        }
        Self::make_bin(val, left, right)
    }

    #[must_use]
    pub fn cons(val: V, node: &Rc<Self>) -> Rc<Self> {
        match node.as_ref() {
            Self::Tip => Self::singleton(val),
            Self::Bin {
                val: v,
                left,
                right,
                ..
            } => Self::balance(v.clone(), Self::cons(val, left), Rc::clone(right)),
        }
    }

    #[must_use]
    pub fn snoc(node: &Rc<Self>, val: V) -> Rc<Self> {
        match node.as_ref() {
            Self::Tip => Self::singleton(val),
            Self::Bin {
                val: v,
                left,
                right,
                ..
            } => Self::balance(v.clone(), Rc::clone(left), Self::snoc(right, val)),
        }
    }

    #[must_use]
    pub fn view_l(node: &Rc<Self>) -> Option<(V, Rc<Self>)> {
        match node.as_ref() {
            Self::Tip => None,
            Self::Bin {
                val, left, right, ..
            } => {
                if left.is_empty() {
                    Some((val.clone(), Rc::clone(right)))
                } else {
                    let (v, nl) = Self::view_l(left)?;
                    Some((v, Self::balance(val.clone(), nl, Rc::clone(right))))
                }
            }
        }
    }

    #[must_use]
    pub fn view_r(node: &Rc<Self>) -> Option<(Rc<Self>, V)> {
        match node.as_ref() {
            Self::Tip => None,
            Self::Bin {
                val, left, right, ..
            } => {
                if right.is_empty() {
                    Some((Rc::clone(left), val.clone()))
                } else {
                    let (nr, v) = Self::view_r(right)?;
                    Some((Self::balance(val.clone(), Rc::clone(left), nr), v))
                }
            }
        }
    }

    #[must_use]
    pub fn append(left: &Rc<Self>, right: &Rc<Self>) -> Rc<Self> {
        if left.is_empty() {
            return Rc::clone(right);
        }
        if right.is_empty() {
            return Rc::clone(left);
        }
        let (mid, rest_r) = Self::view_l(right).expect("non-empty right");
        Self::join(Rc::clone(left), mid, rest_r)
    }

    #[must_use]
    pub fn get(&self, mut index: usize) -> Option<V> {
        let mut cur = self;
        while let Self::Bin {
            val, left, right, ..
        } = cur
        {
            let lsize = left.len();
            if index < lsize {
                cur = left;
            } else if index == lsize {
                return Some(val.clone());
            } else {
                index -= lsize + 1;
                cur = right;
            }
        }
        None
    }

    #[must_use]
    pub fn update(node: &Rc<Self>, index: usize, new_val: V) -> Rc<Self> {
        match node.as_ref() {
            Self::Tip => Rc::clone(node),
            Self::Bin {
                val, left, right, ..
            } => {
                let lsize = left.len();
                if index < lsize {
                    Self::make_bin(
                        val.clone(),
                        Self::update(left, index, new_val),
                        Rc::clone(right),
                    )
                } else if index == lsize {
                    Self::make_bin(new_val, Rc::clone(left), Rc::clone(right))
                } else {
                    Self::make_bin(
                        val.clone(),
                        Rc::clone(left),
                        Self::update(right, index - lsize - 1, new_val),
                    )
                }
            }
        }
    }

    #[must_use]
    pub fn split_at(node: &Rc<Self>, index: usize) -> (Rc<Self>, Rc<Self>) {
        if index == 0 {
            return (Self::empty(), Rc::clone(node));
        }
        if index >= node.len() {
            return (Rc::clone(node), Self::empty());
        }
        match node.as_ref() {
            Self::Tip => (Self::empty(), Self::empty()),
            Self::Bin {
                val, left, right, ..
            } => {
                let lsize = left.len();
                if index < lsize {
                    let (ll, lr) = Self::split_at(left, index);
                    (ll, Self::join(lr, val.clone(), Rc::clone(right)))
                } else if index == lsize {
                    (Rc::clone(left), Self::cons(val.clone(), right))
                } else {
                    let (rl, rr) = Self::split_at(right, index - lsize - 1);
                    (Self::join(Rc::clone(left), val.clone(), rl), rr)
                }
            }
        }
    }

    #[must_use]
    pub fn reverse(node: &Rc<Self>) -> Rc<Self> {
        match node.as_ref() {
            Self::Tip => Self::empty(),
            Self::Bin {
                val, left, right, ..
            } => Self::make_bin(val.clone(), Self::reverse(right), Self::reverse(left)),
        }
    }

    pub fn collect_into(&self, out: &mut Vec<V>) {
        if let Self::Bin {
            val, left, right, ..
        } = self
        {
            left.collect_into(out);
            out.push(val.clone());
            right.collect_into(out);
        }
    }

    #[must_use]
    pub fn to_vec(&self) -> Vec<V> {
        let mut out = Vec::with_capacity(self.len());
        self.collect_into(&mut out);
        out
    }

    #[must_use]
    pub fn from_slice(slice: &[V]) -> Rc<Self> {
        if slice.is_empty() {
            return Self::empty();
        }
        let mid = slice.len() / 2;
        let left = Self::from_slice(&slice[..mid]);
        let right = Self::from_slice(&slice[mid + 1..]);
        Self::make_bin(slice[mid].clone(), left, right)
    }
}

/// Adjacency-list graph (`Data.Graph`) with total traversal and SCC algorithms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphData {
    pub bounds: (i64, i64),
    pub adj: BTreeMap<i64, Vec<i64>>,
    pub edge_list: Vec<(i64, i64)>,
}

impl GraphData {
    #[must_use]
    pub fn build(bounds: (i64, i64), raw_edges: Vec<(i64, i64)>) -> Self {
        let (lo, hi) = bounds;
        let mut adj: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        if lo <= hi {
            for v in lo..=hi {
                adj.insert(v, Vec::new());
            }
        }
        let mut edge_list = Vec::new();
        for (u, v) in raw_edges {
            if u >= lo && u <= hi && v >= lo && v <= hi {
                adj.entry(u).or_default().push(v);
                edge_list.push((u, v));
            }
        }
        Self {
            bounds,
            adj,
            edge_list,
        }
    }

    #[must_use]
    pub fn vertices(&self) -> Vec<i64> {
        self.adj.keys().copied().collect()
    }

    #[must_use]
    pub fn reachable(&self, start: i64) -> Vec<i64> {
        if !self.adj.contains_key(&start) {
            return Vec::new();
        }
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        let mut out = Vec::new();
        visited.insert(start);
        queue.push_back(start);
        while let Some(u) = queue.pop_front() {
            out.push(u);
            if let Some(nbrs) = self.adj.get(&u) {
                for &v in nbrs {
                    if visited.insert(v) {
                        queue.push_back(v);
                    }
                }
            }
        }
        out
    }

    #[must_use]
    pub fn path(&self, start: i64, goal: i64) -> bool {
        if !self.adj.contains_key(&start) || !self.adj.contains_key(&goal) {
            return false;
        }
        if start == goal {
            return true;
        }
        let mut visited = BTreeSet::new();
        let mut queue = VecDeque::new();
        visited.insert(start);
        queue.push_back(start);
        while let Some(u) = queue.pop_front() {
            if let Some(nbrs) = self.adj.get(&u) {
                for &v in nbrs {
                    if v == goal {
                        return true;
                    }
                    if visited.insert(v) {
                        queue.push_back(v);
                    }
                }
            }
        }
        false
    }

    #[must_use]
    pub fn top_sort(&self) -> Vec<i64> {
        let mut visited = BTreeSet::new();
        let mut post = Vec::new();
        for &v in self.adj.keys() {
            if !visited.contains(&v) {
                self.dfs_post(v, &mut visited, &mut post);
            }
        }
        post.reverse();
        post
    }

    fn dfs_post(&self, u: i64, visited: &mut BTreeSet<i64>, post: &mut Vec<i64>) {
        visited.insert(u);
        if let Some(nbrs) = self.adj.get(&u) {
            for &v in nbrs {
                if !visited.contains(&v) {
                    self.dfs_post(v, visited, post);
                }
            }
        }
        post.push(u);
    }

    /// Tarjan's strongly connected components algorithm.
    #[must_use]
    pub fn scc(&self) -> Vec<Vec<i64>> {
        struct State {
            index: usize,
            indices: BTreeMap<i64, usize>,
            lowlink: BTreeMap<i64, usize>,
            on_stack: BTreeSet<i64>,
            stack: Vec<i64>,
            out: Vec<Vec<i64>>,
        }

        fn strongconnect(g: &GraphData, v: i64, st: &mut State) {
            let v_idx = st.index;
            st.indices.insert(v, v_idx);
            st.lowlink.insert(v, v_idx);
            st.index += 1;
            st.stack.push(v);
            st.on_stack.insert(v);

            if let Some(nbrs) = g.adj.get(&v) {
                for &w in nbrs {
                    if !st.indices.contains_key(&w) {
                        strongconnect(g, w, st);
                        let wl = st.lowlink[&w];
                        let vl = st.lowlink[&v];
                        if wl < vl {
                            st.lowlink.insert(v, wl);
                        }
                    } else if st.on_stack.contains(&w) {
                        let wi = st.indices[&w];
                        let vl = st.lowlink[&v];
                        if wi < vl {
                            st.lowlink.insert(v, wi);
                        }
                    }
                }
            }

            if st.lowlink[&v] == v_idx {
                let mut comp = Vec::new();
                while let Some(w) = st.stack.pop() {
                    st.on_stack.remove(&w);
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                st.out.push(comp);
            }
        }

        let mut st = State {
            index: 0,
            indices: BTreeMap::new(),
            lowlink: BTreeMap::new(),
            on_stack: BTreeSet::new(),
            stack: Vec::new(),
            out: Vec::new(),
        };
        for &v in self.adj.keys() {
            if !st.indices.contains_key(&v) {
                strongconnect(self, v, &mut st);
            }
        }
        st.out.reverse();
        st.out
    }
}
