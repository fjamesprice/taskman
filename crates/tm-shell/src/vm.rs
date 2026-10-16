//! View models for `{Binding}` in XAML loaded with `XamlReader::Load`.
//!
//! Rust has no XAML compiler, so there is no generated `IXamlType` for our view models.
//! `{Binding}` falls back to `ICustomPropertyProvider` on the source object, which this
//! property bag implements: each named value is a boxed `IInspectable`, `SetValue` from
//! two-way bindings is forwarded to a Rust callback, and changes raise
//! `INotifyPropertyChanged.PropertyChanged`. Single-threaded: used on the UI thread only.

use std::cell::RefCell;
use std::collections::HashMap;
use tm_xaml::Windows::UI::Xaml::Data::{
    ICustomProperty, ICustomPropertyProvider, ICustomPropertyProvider_Impl, ICustomProperty_Impl, INotifyPropertyChanged,
    INotifyPropertyChanged_Impl, PropertyChangedEventArgs, PropertyChangedEventHandler,
};
use tm_xaml::Windows::UI::Xaml::Interop::{TypeKind, TypeName};
use windows::Foundation::{IPropertyValue, PropertyValue};
use windows_core::{implement, ComObject, IInspectable, IUnknownImpl, Interface, Ref, Result, HSTRING};

type SetHook = Box<dyn Fn(&str, &IInspectable)>;

#[implement(ICustomPropertyProvider, INotifyPropertyChanged)]
pub struct ViewModel {
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    values: HashMap<String, IInspectable>,
    handlers: Vec<(i64, PropertyChangedEventHandler)>,
    next_token: i64,
    on_set: Option<std::rc::Rc<SetHook>>,
}

/// Handle to a view model owned by Rust code; clones share the object.
#[derive(Clone)]
pub struct Vm(ComObject<ViewModel>);

impl Vm {
    pub fn new() -> Self {
        Vm(ComObject::new(ViewModel { state: RefCell::new(State { next_token: 1, ..Default::default() }) }))
    }

    /// The object to assign to `FrameworkElement.DataContext`.
    pub fn as_inspectable(&self) -> IInspectable {
        self.0.to_interface()
    }

    /// Called when a two-way binding writes a property (after the value is stored).
    pub fn on_set(&self, f: impl Fn(&str, &IInspectable) + 'static) {
        self.0.state.borrow_mut().on_set = Some(std::rc::Rc::new(Box::new(f)));
    }

    pub fn set_bool(&self, name: &str, v: bool) {
        if self.get_bool(name) != Some(v) {
            self.set(name, PropertyValue::CreateBoolean(v).ok());
        }
    }

    pub fn set_i32(&self, name: &str, v: i32) {
        if self.get_i32(name) != Some(v) {
            self.set(name, PropertyValue::CreateInt32(v).ok());
        }
    }

    pub fn set_str(&self, name: &str, v: &str) {
        if self.get_str(name).as_deref() != Some(v) {
            self.set(name, PropertyValue::CreateString(&HSTRING::from(v)).ok());
        }
    }

    pub fn get_bool(&self, name: &str) -> Option<bool> {
        self.value(name)?.cast::<IPropertyValue>().ok()?.GetBoolean().ok()
    }

    pub fn get_i32(&self, name: &str) -> Option<i32> {
        self.value(name)?.cast::<IPropertyValue>().ok()?.GetInt32().ok()
    }

    pub fn get_str(&self, name: &str) -> Option<String> {
        Some(self.value(name)?.cast::<IPropertyValue>().ok()?.GetString().ok()?.to_string())
    }

    fn value(&self, name: &str) -> Option<IInspectable> {
        self.0.state.borrow().values.get(name).cloned()
    }

    fn set(&self, name: &str, v: Option<IInspectable>) {
        let Some(v) = v else { return };
        self.0.state.borrow_mut().values.insert(name.to_string(), v);
        raise(&self.0, name);
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

fn raise(obj: &ComObject<ViewModel>, name: &str) {
    // Copy the handlers out so a handler can (un)subscribe without a RefCell conflict.
    let handlers: Vec<PropertyChangedEventHandler> = obj.state.borrow().handlers.iter().map(|(_, h)| h.clone()).collect();
    if handlers.is_empty() {
        return;
    }
    let Ok(args) = PropertyChangedEventArgs::CreateInstance(&HSTRING::from(name)) else { return };
    let sender: IInspectable = obj.to_interface();
    for h in handlers {
        let _ = h.Invoke(&sender, &args);
    }
}

impl ICustomPropertyProvider_Impl for ViewModel_Impl {
    fn GetCustomProperty(&self, name: &HSTRING) -> Result<ICustomProperty> {
        let owner: ComObject<ViewModel> = self.to_object();
        Ok(ComObject::new(Property { name: name.clone(), owner }).into_interface())
    }

    fn GetIndexedProperty(&self, _name: &HSTRING, _type: &TypeName) -> Result<ICustomProperty> {
        Err(windows_core::Error::from_hresult(windows_core::HRESULT(0x80004001u32 as i32)))
    }

    fn GetStringRepresentation(&self) -> Result<HSTRING> {
        Ok(HSTRING::from("Taskman.ViewModel"))
    }

    fn Type(&self) -> Result<TypeName> {
        Ok(object_type())
    }
}

impl INotifyPropertyChanged_Impl for ViewModel_Impl {
    fn PropertyChanged(&self, handler: Ref<PropertyChangedEventHandler>) -> Result<i64> {
        let mut st = self.state.borrow_mut();
        let token = st.next_token;
        st.next_token += 1;
        if let Some(h) = handler.as_ref() {
            st.handlers.push((token, h.clone()));
        }
        Ok(token)
    }

    fn RemovePropertyChanged(&self, token: i64) -> Result<()> {
        self.state.borrow_mut().handlers.retain(|(t, _)| *t != token);
        Ok(())
    }
}

fn object_type() -> TypeName {
    TypeName { Name: HSTRING::from("Object"), Kind: TypeKind::Metadata }
}

#[implement(ICustomProperty)]
struct Property {
    name: HSTRING,
    owner: ComObject<ViewModel>,
}

impl ICustomProperty_Impl for Property_Impl {
    fn Type(&self) -> Result<TypeName> {
        Ok(object_type())
    }

    fn Name(&self) -> Result<HSTRING> {
        Ok(self.name.clone())
    }

    fn GetValue(&self, _target: Ref<IInspectable>) -> Result<IInspectable> {
        let key = self.name.to_string();
        // A missing value reads as null, which bindings treat as the target's default.
        match self.owner.state.borrow().values.get(&key) {
            Some(v) => Ok(v.clone()),
            None => Err(windows_core::Error::empty()),
        }
    }

    fn SetValue(&self, _target: Ref<IInspectable>, value: Ref<IInspectable>) -> Result<()> {
        let key = self.name.to_string();
        let Some(v) = value.as_ref().cloned() else { return Ok(()) };
        let changed = {
            let mut st = self.owner.state.borrow_mut();
            let same = st.values.get(&key).is_some_and(|old| same_value(old, &v));
            st.values.insert(key.clone(), v.clone());
            !same
        };
        if changed {
            let hook = self.owner.state.borrow().on_set.clone();
            if let Some(h) = hook {
                h(&key, &v);
            }
            raise(&self.owner, &key);
        }
        Ok(())
    }

    fn GetIndexedValue(&self, _target: Ref<IInspectable>, _index: Ref<IInspectable>) -> Result<IInspectable> {
        Err(windows_core::Error::from_hresult(windows_core::HRESULT(0x80004001u32 as i32)))
    }

    fn SetIndexedValue(&self, _target: Ref<IInspectable>, _value: Ref<IInspectable>, _index: Ref<IInspectable>) -> Result<()> {
        Err(windows_core::Error::from_hresult(windows_core::HRESULT(0x80004001u32 as i32)))
    }

    fn CanWrite(&self) -> Result<bool> {
        Ok(true)
    }

    fn CanRead(&self) -> Result<bool> {
        Ok(true)
    }
}

fn same_value(a: &IInspectable, b: &IInspectable) -> bool {
    if a.as_raw() == b.as_raw() {
        return true;
    }
    let (Ok(pa), Ok(pb)) = (a.cast::<IPropertyValue>(), b.cast::<IPropertyValue>()) else { return false };
    if let (Ok(x), Ok(y)) = (pa.GetInt32(), pb.GetInt32()) {
        return x == y;
    }
    if let (Ok(x), Ok(y)) = (pa.GetBoolean(), pb.GetBoolean()) {
        return x == y;
    }
    if let (Ok(x), Ok(y)) = (pa.GetString(), pb.GetString()) {
        return x == y;
    }
    false
}

/// Reads a boxed value written by a binding as i32 (ComboBox.SelectedIndex) or bool
/// (CheckBox.IsChecked arrives as IReference<bool>).
pub fn as_i32(v: &IInspectable) -> Option<i32> {
    v.cast::<IPropertyValue>().ok()?.GetInt32().ok()
}

pub fn as_bool(v: &IInspectable) -> Option<bool> {
    v.cast::<IPropertyValue>().ok()?.GetBoolean().ok()
}
