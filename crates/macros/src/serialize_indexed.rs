//! `#[derive(SerializeIndexed)]`: `Serialize` for an enum, naming a variant by its number.
//!
//! What `serde_derive` writes for a variant is its name, and `rmp-serde` writes the name as it is
//! given, where a saved state holds millions of them: `BarePath` is nine bytes and the number is
//! one. The number is what a format that is not meant to be read by people is given; a format that
//! is (JSON) is given what `serde_derive` gives, so the two derives agree where they are read
//! side by side. `serde_derive`'s `Deserialize` reads a variant by its number or by its name, in
//! every format, so it is the one to pair this with and nothing needs to change on that side.
//!
//! The shapes written are those of `serde_derive`: a unit variant is the variant, any other is a
//! map of one entry from the variant to its fields, a lone field of a tuple variant on its own and
//! the fields of any other as a sequence.
//!
//! Of the `#[serde(..)]` attributes, the two this crate's enums use are read, and any other is
//! refused, as what it asks would be asked of one derive and not of the other: `rename = ".."` of
//! the enum or of a variant (the name a format for people is given) and `with = ".."` of a field
//! (of an enum with no generics, as what is written is a type that names that of the field).

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::{Attribute, Fields, LitStr, Path};

/// What serde implements `Serialize` for tuples up to.
const MAX_FIELDS: usize = 16;

#[derive(Default)]
struct Serde {
    rename: Option<LitStr>,
    with: Option<Path>,
}

impl Serde {
    fn read(attrs: &[Attribute], renames: bool, withs: bool) -> syn::Result<Self> {
        let mut read = Self::default();
        for attr in attrs.iter().filter(|attr| attr.path().is_ident("serde")) {
            attr.parse_nested_meta(|meta| {
                if renames && meta.path.is_ident("rename") {
                    read.rename = Some(meta.value()?.parse()?);
                } else if withs && meta.path.is_ident("with") {
                    read.with = Some(meta.value()?.parse::<LitStr>()?.parse()?);
                } else {
                    return Err(meta.error(
                        "SerializeIndexed reads `rename` of an enum or a variant and `with` of a \
                         field: derive `Serialize` for what asks for more",
                    ));
                }
                Ok(())
            })?;
        }
        Ok(read)
    }
}

pub(crate) fn derive(mut s: synstructure::Structure<'_>) -> TokenStream {
    match plan(&s) {
        Ok(name) => {
            s.add_bounds(synstructure::AddBounds::Generics);
            let mut number = 0u32;
            let arms = s.each_variant(|variant| {
                let this = number;
                number += 1;
                arm(&name, this, variant)
            });
            s.bound_impl(
                quote!(::serde::Serialize),
                quote! {
                    fn serialize<__S>(&self, __serializer: __S) -> ::core::result::Result<__S::Ok, __S::Error>
                    where
                        __S: ::serde::Serializer,
                    {
                        match *self { #arms }
                    }
                },
            )
        }
        Err(error) => error.to_compile_error(),
    }
}

/// What is asked of this enum, or what is refused, and the name it is given in a format for people.
fn plan(s: &synstructure::Structure<'_>) -> syn::Result<LitStr> {
    let ast = s.ast();
    let syn::Data::Enum(data) = &ast.data else {
        return Err(syn::Error::new_spanned(
            &ast.ident,
            "SerializeIndexed is for enums: a struct has no variants to number",
        ));
    };
    let name = Serde::read(&ast.attrs, true, false)?
        .rename
        .unwrap_or_else(|| LitStr::new(&ast.ident.to_string(), ast.ident.span()));
    let generic = ast.generics.params.iter().next().is_some();
    for variant in &data.variants {
        if variant.fields.len() > MAX_FIELDS {
            return Err(syn::Error::new_spanned(
                &variant.ident,
                "SerializeIndexed is for variants of at most 16 fields",
            ));
        }
        Serde::read(&variant.attrs, true, false)?;
        for field in &variant.fields {
            if Serde::read(&field.attrs, false, true)?.with.is_some() && generic {
                return Err(syn::Error::new_spanned(
                    field,
                    "SerializeIndexed reads `with` of the fields of an enum with no generics",
                ));
            }
        }
    }
    Ok(name)
}

fn arm(name: &LitStr, number: u32, variant: &synstructure::VariantInfo<'_>) -> TokenStream {
    let ident = &variant.ast().ident;
    let renamed = Serde::read(variant.ast().attrs, true, false).ok().and_then(|read| read.rename);
    let variant_name = renamed.unwrap_or_else(|| LitStr::new(&ident.to_string(), ident.span()));
    let bindings = variant.bindings();
    let count = bindings.len();

    // Each field as what is handed to the serializer: itself, or what a `with` module makes of it.
    let mut wrappers = Vec::new();
    let values: Vec<TokenStream> = bindings
        .iter()
        .enumerate()
        .map(|(position, binding)| {
            let attrs = &binding.ast().attrs;
            match Serde::read(attrs, false, true).ok().and_then(|read| read.with) {
                None => quote!(#binding),
                Some(module) => {
                    let wrapper = format_ident!("__With{position}");
                    let ty = &binding.ast().ty;
                    wrappers.push(quote! {
                        struct #wrapper<'__a>(&'__a #ty);

                        impl ::serde::Serialize for #wrapper<'_> {
                            fn serialize<__S>(&self, __serializer: __S) -> ::core::result::Result<__S::Ok, __S::Error>
                            where
                                __S: ::serde::Serializer,
                            {
                                #module::serialize(self.0, __serializer)
                            }
                        }
                    });
                    quote!(&#wrapper(#binding))
                }
            }
        })
        .collect();

    // `()` is nil, where the fields of a variant of none are a sequence of none.
    let fields = if count == 0 { quote!(&[(); 0]) } else { quote!(&(#(#values,)*)) };
    let by_number = |value: TokenStream| {
        quote! {{
            use ::serde::ser::SerializeMap as _;
            let mut __map = ::serde::Serializer::serialize_map(__serializer, ::core::option::Option::Some(1))?;
            __map.serialize_entry(&#number, #value)?;
            __map.end()
        }}
    };

    let write = match variant.ast().fields {
        Fields::Unit => quote! {
            if ::serde::Serializer::is_human_readable(&__serializer) {
                ::serde::Serializer::serialize_unit_variant(__serializer, #name, #number, #variant_name)
            } else {
                ::serde::Serializer::serialize_u32(__serializer, #number)
            }
        },
        Fields::Unnamed(_) if count == 1 => {
            let field = &values[0];
            let numbered = by_number(quote!(#field));
            quote! {
                if ::serde::Serializer::is_human_readable(&__serializer) {
                    ::serde::Serializer::serialize_newtype_variant(
                        __serializer, #name, #number, #variant_name, #field,
                    )
                } else #numbered
            }
        }
        Fields::Unnamed(_) => {
            let numbered = by_number(fields);
            quote! {
                if ::serde::Serializer::is_human_readable(&__serializer) {
                    use ::serde::ser::SerializeTupleVariant as _;
                    let mut __variant = ::serde::Serializer::serialize_tuple_variant(
                        __serializer, #name, #number, #variant_name, #count,
                    )?;
                    #(__variant.serialize_field(#values)?;)*
                    __variant.end()
                } else #numbered
            }
        }
        Fields::Named(_) => {
            let numbered = by_number(fields);
            let names = bindings.iter().map(|binding| {
                let ident = binding.ast().ident.as_ref().expect("a named field has a name");
                LitStr::new(&ident.to_string(), ident.span())
            });
            quote! {
                if ::serde::Serializer::is_human_readable(&__serializer) {
                    use ::serde::ser::SerializeStructVariant as _;
                    let mut __variant = ::serde::Serializer::serialize_struct_variant(
                        __serializer, #name, #number, #variant_name, #count,
                    )?;
                    #(__variant.serialize_field(#names, #values)?;)*
                    __variant.end()
                } else #numbered
            }
        }
    };
    quote! {{ #(#wrappers)* #write }}
}
