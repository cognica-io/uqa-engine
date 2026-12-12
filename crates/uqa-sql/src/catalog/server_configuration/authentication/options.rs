//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Authentication syntax resolves method and option names once. Field order follows `pg_hba_file_rules`.

use super::{hba::Transport, Token};
use std::collections::BTreeMap;

macro_rules! keywords {
    ($kind:ident {$($variant:ident => $word:literal),+ $(,)?})=>{
        #[derive(Clone,Copy,Debug,PartialEq,Eq,PartialOrd,Ord)]
        pub(super) enum $kind { $($variant),+ }
        impl $kind {
            fn keyword(word:&str)->Option<Self> {
                match word {
                    $($word=>Some(Self::$variant),)+
                    _=>None,
                }
            }

            pub(super) fn name(self)->&'static str {
                match self {$(
                    Self::$variant=>$word,
                )+}
            }
        }
    }
}

keywords!(Method {
    Trust=>"trust",Reject=>"reject",Password=>"password",MD5=>"md5",SCRAM=>"scram-sha-256",
    GSS=>"gss",SSPI=>"sspi",Ident=>"ident",Peer=>"peer",PAM=>"pam",BSD=>"bsd",
    LDAP=>"ldap",Cert=>"cert",RADIUS=>"radius",OAuth=>"oauth",
});

impl Method {
    pub(super) fn parse(input: &str, transport: Transport) -> Result<Self, String> {
        match Self::keyword(input) {
            None => Err(format!("invalid authentication method \"{input}\"")),
            Some(Self::BSD | Self::SSPI) => Err(format!(
                "invalid authentication method \"{input}\": not supported by this build"
            )),
            Some(Self::Ident) if transport == Transport::Local => Ok(Self::Peer),
            Some(Self::GSS) if transport == Transport::Local => {
                Err("gssapi authentication is not supported on local sockets".into())
            }
            Some(Self::Peer) if transport != Transport::Local => {
                Err("peer authentication is only supported on local sockets".into())
            }
            Some(Self::Cert) if transport != Transport::SSL => {
                Err("cert authentication is only supported on hostssl connections".into())
            }
            Some(method) => Ok(method),
        }
    }
}

keywords!(Key {
    IncludeRealm=>"include_realm", Realm=>"krb_realm", Map=>"map", Certificate=>"clientcert",
    PAMService=>"pamservice",
    LDAPServer=>"ldapserver",LDAPPort=>"ldapport",LDAPScheme=>"ldapscheme",LDAPTLS=>"ldaptls",
    LDAPPrefix=>"ldapprefix",LDAPSuffix=>"ldapsuffix",LDAPBaseDN=>"ldapbasedn",LDAPBindDN=>"ldapbinddn",
    LDAPPassword=>"ldapbindpasswd",LDAPAttribute=>"ldapsearchattribute",LDAPFilter=>"ldapsearchfilter",LDAPScope=>"ldapscope",
    RADIUSServers=>"radiusservers",RADIUSSecrets=>"radiussecrets",RADIUSIdentifiers=>"radiusidentifiers",RADIUSPorts=>"radiusports",
    Issuer=>"issuer",Scope=>"scope",Validator=>"validator",Delegate=>"delegate_ident_mapping",
    ClientName=>"clientname",PAMHost=>"pam_use_hostname",LDAPURL=>"ldapurl",
    CompatibleRealm=>"compat_realm",PrincipalName=>"upn_username",
});

type Options = BTreeMap<Key, String>;

impl Key {
    fn check(self, method: Method, transport: Transport) -> Result<(), String> {
        use Key::{
            Certificate, ClientName, CompatibleRealm, Delegate, IncludeRealm, Issuer, Map, PAMHost,
            PAMService, PrincipalName, RADIUSIdentifiers, RADIUSPorts, RADIUSSecrets,
            RADIUSServers, Realm, Scope, Validator,
        };
        let allowed = match self {
            Map if matches!(
                method,
                Method::Ident
                    | Method::Peer
                    | Method::GSS
                    | Method::SSPI
                    | Method::Cert
                    | Method::OAuth
            ) =>
            {
                return Ok(())
            }
            Map => "ident, peer, gssapi, sspi, cert, and oauth",
            ClientName | Certificate if transport == Transport::SSL => return Ok(()),
            ClientName | Certificate => {
                return Err(format!(
                    "{} can only be configured for \"hostssl\" rows",
                    self.name()
                ))
            }
            IncludeRealm | Realm if matches!(method, Method::GSS | Method::SSPI) => return Ok(()),
            IncludeRealm | Realm => "gssapi and sspi",
            key => {
                let required = match key {
                    CompatibleRealm | PrincipalName => Method::SSPI,
                    PAMService | PAMHost => Method::PAM,
                    RADIUSServers | RADIUSSecrets | RADIUSIdentifiers | RADIUSPorts => {
                        Method::RADIUS
                    }
                    Scope | Issuer | Delegate | Validator => Method::OAuth,
                    _ => Method::LDAP,
                };
                if method == required {
                    return Ok(());
                }
                required.name()
            }
        };
        Err(format!(
            "authentication option \"{}\" is only valid for authentication methods {allowed}",
            self.name()
        ))
    }
}

/// Some option parsers reject the entry but only write to the server log.
/// In that case the view keeps any earlier warning, with no parsed fields.
pub(super) fn parse(
    method: Method,
    transport: Transport,
    options: impl Iterator<Item = Token>,
) -> Result<Option<Vec<String>>, String> {
    let mut parsed = Options::new();
    match method {
        Method::GSS | Method::SSPI => {
            parsed.insert(Key::IncludeRealm, true.to_string());
        }
        Method::Cert => {
            parsed.insert(Key::Certificate, "verify-full".into());
        }
        Method::LDAP => {
            parsed.insert(Key::LDAPScope, LDAPScope::Subtree.code());
        }
        _ => {}
    }
    for token in options {
        let (name, value) = token.text.split_once('=').ok_or_else(|| {
            format!(
                "authentication option not in name=value format: {}",
                token.text
            )
        })?;
        let key = Key::keyword(name)
            .filter(|key| *key != Key::LDAPScope)
            .ok_or_else(|| format!("unrecognized authentication option name: \"{name}\""))?;
        key.check(method, transport)?;
        match key {
            Key::Certificate if value == "verify-ca" && method == Method::Cert => return Err(
                "clientcert can only be set to \"verify-full\" when using \"cert\" authentication"
                    .into(),
            ),
            Key::Certificate if !matches!(value, "verify-ca" | "verify-full") => return Ok(None),
            Key::ClientName if !matches!(value, "CN" | "DN") => return Ok(None),
            Key::ClientName | Key::PAMHost => {}
            Key::LDAPTLS | Key::IncludeRealm | Key::Delegate => {
                if value == "1" {
                    parsed.insert(key, true.to_string());
                } else {
                    parsed.remove(&key);
                }
            }
            Key::LDAPPort => {
                let port = value
                    .parse::<i32>()
                    .ok()
                    .filter(|&n| n != 0)
                    .ok_or_else(|| format!("invalid LDAP port number: \"{value}\""))?;
                parsed.insert(key, port.to_string());
            }
            Key::LDAPURL => ldap_url(&mut parsed, value)?,
            Key::LDAPScheme if !matches!(value, "ldap" | "ldaps") => {
                return Err(format!("invalid ldapscheme value: \"{value}\""))
            }
            _ => {
                parsed.insert(key, value.into());
            }
        }
    }
    match method {
        Method::LDAP => check_ldap(&parsed)?,
        Method::RADIUS if !check_radius(&parsed)? => return Ok(None),
        Method::OAuth => {
            require(&parsed, method, Key::Scope)?;
            require(&parsed, method, Key::Issuer)?;
            return Err(
                "oauth_validator_libraries must be set for authentication method oauth".into(),
            );
        }
        _ => {}
    }
    Ok(Some(
        parsed
            .into_iter()
            .map(|(key, value)| format!("{}={value}", key.name()))
            .collect(),
    ))
}

fn require(options: &Options, method: Method, key: Key) -> Result<&str, String> {
    options.get(&key).map(String::as_str).ok_or_else(|| {
        format!(
            "authentication method \"{}\" requires argument \"{}\" to be set",
            method.name(),
            key.name()
        )
    })
}

fn check_ldap(options: &Options) -> Result<(), String> {
    let simple = options.contains_key(&Key::LDAPPrefix) || options.contains_key(&Key::LDAPSuffix);
    if simple
        && [
            Key::LDAPBaseDN,
            Key::LDAPBindDN,
            Key::LDAPPassword,
            Key::LDAPAttribute,
            Key::LDAPFilter,
        ]
        .iter()
        .any(|key| options.contains_key(key))
    {
        return Err("cannot mix options for simple bind and search+bind modes".into());
    }
    if !simple && !options.contains_key(&Key::LDAPBaseDN) {
        return Err("authentication method \"ldap\" requires argument \"ldapbasedn\", \"ldapprefix\", or \"ldapsuffix\" to be set".into());
    }
    if options.contains_key(&Key::LDAPFilter) && options.contains_key(&Key::LDAPAttribute) {
        return Err("cannot use ldapsearchattribute together with ldapsearchfilter".into());
    }
    Ok(())
}

fn check_radius(options: &Options) -> Result<bool, String> {
    use crate::semantics::parameters::identifier_list::split_identifier_list;
    let mut servers = 0;
    for (key, kind) in [
        (Key::RADIUSServers, "servers"),
        (Key::RADIUSSecrets, "secrets"),
        (Key::RADIUSPorts, "ports"),
        (Key::RADIUSIdentifiers, "identifiers"),
    ] {
        let value = if matches!(key, Key::RADIUSServers | Key::RADIUSSecrets) {
            require(options, Method::RADIUS, key)?
        } else if let Some(value) = options.get(&key) {
            value
        } else {
            continue;
        };
        let Some(list) = split_identifier_list(value, b',') else {
            if key == Key::RADIUSPorts {
                return Err(format!("invalid RADIUS port number: \"{value}\""));
            }
            return Ok(false);
        };
        if key == Key::RADIUSPorts
            && list
                .iter()
                .any(|port| !port.parse::<i32>().is_ok_and(|p| p != 0))
        {
            return Ok(false);
        }
        let count = list.len();
        if count == 0 {
            return Err(format!("list of RADIUS {kind} cannot be empty"));
        }
        if key == Key::RADIUSServers {
            servers = count;
        }
        if count != 1 && count != servers {
            return Err(format!("the number of RADIUS {kind} ({count}) must be 1 or the same as the number of RADIUS servers ({servers})"));
        }
    }
    Ok(true)
}

enum LDAPScope {
    OneLevel = 1,
    Subtree = 2,
}

impl LDAPScope {
    fn code(self) -> String {
        (self as i32).to_string()
    }
}

fn ldap_url(options: &mut Options, url: &str) -> Result<(), String> {
    let invalid = || format!("could not parse LDAP URL \"{url}\": Time limit exceeded");
    let (scheme, rest) = url.split_once("://").ok_or_else(invalid)?;
    let default_port = match scheme {
        "ldap" => 389,
        "ldaps" => 636,
        _ => return Err(invalid()),
    };
    let (authority, path) = rest
        .split_once('/')
        .map_or((rest, None), |(a, p)| (a, Some(p)));
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !authority.ends_with(']') => {
            (host, port.parse::<u16>().map_err(|_| invalid())?)
        }
        _ => (authority, default_port),
    };
    options.insert(Key::LDAPScheme, scheme.into());
    if !host.is_empty() {
        options.insert(Key::LDAPServer, host.trim_matches(['[', ']']).into());
    }
    options.insert(Key::LDAPPort, port.to_string());
    options.remove(&Key::LDAPScope);
    if let Some(path) = path {
        let mut parts = path.split('?');
        options.insert(Key::LDAPBaseDN, parts.next().unwrap_or_default().into());
        if let Some(attribute) = parts
            .next()
            .and_then(|v| v.split(',').next())
            .filter(|s| !s.is_empty())
        {
            options.insert(Key::LDAPAttribute, attribute.into());
        }
        match parts.next() {
            Some("one") => {
                options.insert(Key::LDAPScope, LDAPScope::OneLevel.code());
            }
            Some("sub") => {
                options.insert(Key::LDAPScope, LDAPScope::Subtree.code());
            }
            Some("" | "base") | None => {}
            _ => return Err(invalid()),
        }
        if let Some(filter) = parts.next().filter(|v| !v.is_empty()) {
            options.insert(Key::LDAPFilter, filter.into());
        }
    }
    Ok(())
}
