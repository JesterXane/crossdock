//! Types resolved from an arch-idl model, with type arguments put in place of type parameters. A record's fields
//! are resolved when asked for, since a record may contain itself inside a list or map.

use arch_idl::{Base, DeclKind, File, Model, Scalar, Target, Type};

/// A resolved type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    Scalar(Scalar),
    Decimal(u8, u8),
    /// An enum: its package and name.
    Enum(String, String),
    Record(RecordRef),
    List(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
    Optional(Box<Ty>),
}

/// A record and its resolved type arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordRef {
    pub package: String,
    pub name: String,
    pub args: Vec<Ty>,
}

/// A resolved record field, request parameter or reply field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldTy {
    pub number: u32,
    pub name: String,
    pub ty: Ty,
}

impl Ty {
    pub fn is_optional(&self) -> bool {
        matches!(self, Ty::Optional(_))
    }

    /// Whether the type is a list or map (not optional).
    pub fn is_collection(&self) -> bool {
        matches!(self, Ty::List(_) | Ty::Map(..))
    }
}

/// Resolves `t`, written in `file` inside a scope with type parameters `params` bound to `args`.
pub fn resolve(
    model: &Model,
    file: &File,
    params: &[arch_idl::Ident],
    args: &[Ty],
    t: &Type,
) -> Ty {
    let base = match &t.base {
        Base::Scalar(s) => Ty::Scalar(*s),
        Base::Decimal(p, s) => Ty::Decimal(num(p), num(s)),
        Base::List(e) => Ty::List(Box::new(resolve(model, file, params, args, e))),
        Base::Map(k, v) => Ty::Map(
            Box::new(resolve(model, file, params, args, k)),
            Box::new(resolve(model, file, params, args, v)),
        ),
        Base::Named(name, targs) => match model.resolve(file, params, &name.text) {
            Some(Target::Param(i)) => args[i].clone(),
            Some(Target::Decl { package, decl }) => match &decl.kind {
                DeclKind::Enum(_) => Ty::Enum(package.name.text.clone(), decl.name.text.clone()),
                DeclKind::Record(_) => Ty::Record(RecordRef {
                    package: package.name.text.clone(),
                    name: decl.name.text.clone(),
                    args: targs
                        .iter()
                        .map(|a| resolve(model, file, params, args, a))
                        .collect(),
                }),
                DeclKind::Service(_) => panic!("`{}` is a service, not a type", name.text),
            },
            None => panic!("`{}` does not resolve in a checked model", name.text),
        },
    };
    if t.optional {
        Ty::Optional(Box::new(base))
    } else {
        base
    }
}

fn num(n: &arch_idl::NumLit) -> u8 {
    n.value()
        .and_then(|v| u8::try_from(v).ok())
        .expect("a checked decimal precision or scale")
}

/// The fields of a record, in ascending number.
pub fn fields(model: &Model, r: &RecordRef) -> Vec<FieldTy> {
    let file = model.package(&r.package).expect("the record's package");
    let decl = file.decl(&r.name).expect("the record");
    let DeclKind::Record(rec) = &decl.kind else {
        panic!("`{}` is not a record", r.name)
    };
    let mut out: Vec<FieldTy> = rec
        .fields
        .iter()
        .map(|f| FieldTy {
            number: f.number(),
            name: f.name.text.clone(),
            ty: resolve(model, file, &rec.params, &r.args, &f.ty),
        })
        .collect();
    out.sort_by_key(|f| f.number);
    out
}

/// An enum's values: number and name.
pub fn enum_values(model: &Model, package: &str, name: &str) -> Vec<(u64, String)> {
    let file = model.package(package).expect("the enum's package");
    let DeclKind::Enum(e) = &file.decl(name).expect("the enum").kind else {
        panic!("`{name}` is not an enum")
    };
    e.values
        .iter()
        .map(|v| {
            (
                v.number.value().expect("a checked number"),
                v.name.text.clone(),
            )
        })
        .collect()
}

/// A method of a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodTy {
    pub package: String,
    pub service: String,
    pub name: String,
    /// The request's parameters; for a client-streaming method, its one stream parameter.
    pub params: Vec<FieldTy>,
    pub result: Ty,
    pub error: Option<Ty>,
    pub client_streams: bool,
    pub server_streams: bool,
}

/// The method `package.Service.method`.
pub fn method(model: &Model, package: &str, service: &str, name: &str) -> Option<MethodTy> {
    let file = model.package(package)?;
    let DeclKind::Service(s) = &file.decl(service)?.kind else {
        return None;
    };
    let m = s.methods.iter().find(|m| m.name.text == name)?;
    let mut params: Vec<FieldTy> = m
        .params
        .iter()
        .map(|p| FieldTy {
            number: p.number(),
            name: p.name.text.clone(),
            ty: resolve(model, file, &[], &[], &p.ty),
        })
        .collect();
    params.sort_by_key(|p| p.number);
    Some(MethodTy {
        package: package.to_owned(),
        service: service.to_owned(),
        name: name.to_owned(),
        params,
        result: resolve(model, file, &[], &[], &m.result),
        error: m.error.as_ref().map(|e| resolve(model, file, &[], &[], e)),
        client_streams: m.client_streams(),
        server_streams: m.result_stream,
    })
}

impl MethodTy {
    /// The reply record's fields: field 1 the result, and field 2 the error.
    pub fn reply_fields(&self) -> Vec<FieldTy> {
        let mut out = vec![FieldTy {
            number: 1,
            name: "value".to_owned(),
            ty: self.result.clone(),
        }];
        if let Some(e) = &self.error {
            out.push(FieldTy {
                number: 2,
                name: "error".to_owned(),
                ty: e.clone(),
            });
        }
        out
    }
}
