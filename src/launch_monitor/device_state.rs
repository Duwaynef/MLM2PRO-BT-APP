//! Slot in the generic `UiState` for state only one driver understands.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

trait DeviceState: Any + fmt::Debug + Send + Sync {
    fn clone_arc(&self) -> Arc<dyn DeviceState>;
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
}

impl<T: Any + Clone + fmt::Debug + Send + Sync> DeviceState for T {
    fn clone_arc(&self) -> Arc<dyn DeviceState> {
        Arc::new(self.clone())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// Holds at most one driver's state. Cloning it (once per UI frame) is O(1);
/// the contents are copied only when they change while a clone is alive.
#[derive(Clone, Default)]
pub struct MonitorStateSlot(Option<Arc<dyn DeviceState>>);

impl MonitorStateSlot {
    /// The stored state, or `None` if it is not a `T`.
    pub fn get<T: Any>(&self) -> Option<&T> {
        // `as_ref` twice: `Arc<dyn DeviceState>` would itself match the blanket impl.
        self.0
            .as_ref()
            .and_then(|state| state.as_ref().as_any().downcast_ref())
    }

    /// The stored state for writing. A missing state, or one that belongs to
    /// another driver, is replaced by `T::default()`.
    pub fn get_or_default<T>(&mut self) -> &mut T
    where
        T: Any + Clone + Default + fmt::Debug + Send + Sync,
    {
        if self.get::<T>().is_none() {
            self.0 = Some(Arc::new(T::default()));
        }
        let state = self.0.as_mut().expect("filled above");
        if Arc::get_mut(state).is_none() {
            let copy = state.as_ref().clone_arc();
            *state = copy;
        }
        Arc::get_mut(state)
            .expect("just made unique")
            .as_any_mut()
            .downcast_mut()
            .expect("type checked above")
    }
}

impl fmt::Debug for MonitorStateSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(state) => state.as_ref().fmt(f),
            None => f.write_str("None"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, Default, PartialEq)]
    struct A(u32);
    #[derive(Clone, Debug, Default, PartialEq)]
    struct B(u32);

    #[test]
    fn snapshots_share_until_written_and_types_never_mix() {
        let mut slot = MonitorStateSlot::default();
        assert!(slot.get::<A>().is_none());
        slot.get_or_default::<A>().0 = 1;

        let snapshot = slot.clone();
        assert!(std::ptr::eq(
            slot.get::<A>().unwrap(),
            snapshot.get::<A>().unwrap()
        ));
        slot.get_or_default::<A>().0 += 1;
        assert_eq!(slot.get::<A>(), Some(&A(2)));
        assert_eq!(snapshot.get::<A>(), Some(&A(1)), "snapshots are immutable");

        assert!(slot.get::<B>().is_none());
        assert_eq!(slot.get_or_default::<B>(), &B(0));
        assert!(slot.get::<A>().is_none(), "replaced by the other driver");
    }
}
