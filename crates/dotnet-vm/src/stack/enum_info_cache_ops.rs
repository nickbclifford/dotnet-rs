use super::{
    VesContext,
    ops::{CachedEnumFormat, EnumInfoCacheEntry, EnumInfoCacheOps},
};
use dotnet_types::TypeDescription;
use dotnet_value::object::ObjectRef;

impl<'a, 'gc> EnumInfoCacheOps<'gc> for VesContext<'a, 'gc> {
    fn cached_enum_info(
        &self,
        enum_type: &TypeDescription,
        storage_type: &dotnet_types::generics::ConcreteType,
    ) -> Option<(ObjectRef<'gc>, bool)> {
        self.local
            .enum_infos
            .borrow()
            .get(&(enum_type.clone(), storage_type.clone()))
            .map(|entry| (entry.info, entry.names_cached))
    }

    fn cache_enum_info(
        &mut self,
        enum_type: TypeDescription,
        storage_type: dotnet_types::generics::ConcreteType,
        entry: EnumInfoCacheEntry<'gc>,
    ) {
        self.local
            .enum_infos
            .borrow_mut()
            .insert((enum_type, storage_type), entry);
    }

    fn format_cached_enum_type(
        &self,
        enum_type: &TypeDescription,
        storage_type: &dotnet_types::generics::ConcreteType,
        value: u128,
    ) -> Option<CachedEnumFormat<'gc>> {
        self.local
            .enum_infos
            .borrow()
            .get(&(enum_type.clone(), storage_type.clone()))
            .and_then(|entry| entry.format_value(value))
    }
}
