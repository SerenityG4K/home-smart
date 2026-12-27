//! Les modèles (« templates ») des annonces : `{{ value_json.temperature | round(1) }}`. Même langue
//! que Home Assistant (Jinja), sans accès à rien d'autre que le message reçu, et bornée en calcul.

use minijinja::value::{Kwargs, Rest, Serde};
use minijinja::{Environment, Error, ErrorKind, UndefinedBehavior, Value as Mini};
use serde_json::{Map, Value};
use std::sync::LazyLock;

fn number(v: &Mini) -> Option<f64> {
    f64::try_from(v.clone()).ok().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n: &f64| n.is_finite())
}

fn or_default<T: Into<Mini>>(n: Option<T>, rest: Rest<Mini>, kw: &Kwargs) -> Result<Mini, Error> {
    let default = kw.get::<Option<Mini>>("default")?.or_else(|| rest.first().cloned());
    n.map(Into::into).or(default).ok_or_else(|| Error::new(ErrorKind::InvalidOperation, "ce n'est pas un nombre"))
}

fn float(v: Mini, rest: Rest<Mini>, kw: Kwargs) -> Result<Mini, Error> {
    or_default(number(&v), rest, &kw)
}

fn int(v: Mini, rest: Rest<Mini>, kw: Kwargs) -> Result<Mini, Error> {
    or_default(number(&v).map(|n| n.trunc() as i64), rest, &kw)
}

fn iif(v: Mini, yes: Option<Mini>, no: Option<Mini>) -> Mini {
    if v.is_true() { yes.unwrap_or_else(|| true.into()) } else { no.unwrap_or_else(|| false.into()) }
}

fn from_json(v: String) -> Result<Mini, Error> {
    serde_json::from_str::<Value>(&v).map(|v| Mini::from(Serde(v))).map_err(|_| Error::new(ErrorKind::InvalidOperation, "ce n'est pas du JSON"))
}

static ENV: LazyLock<Environment<'static>> = LazyLock::new(|| {
    let mut e = Environment::new();
    // Une valeur absente du message donne un texte vide, ignoré ensuite.
    e.set_undefined_behavior(UndefinedBehavior::Chainable);
    e.set_auto_escape_callback(|_| minijinja::AutoEscape::None);
    e.set_fuel(Some(20_000));
    e.set_recursion_limit(40);
    e.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
    e.add_filter("float", float);
    e.add_filter("int", int);
    e.add_filter("iif", iif);
    e.add_filter("is_defined", |v: Mini| v);
    e.add_filter("from_json", from_json);
    e.add_filter("to_json", |v: Mini| serde_json::to_string(&v).unwrap_or_default());
    e.add_filter("multiply", |v: Mini, by: f64| number(&v).map(|n| n * by));
    e.add_filter("add", |v: Mini, by: f64| number(&v).map(|n| n + by));
    e.add_function("float", float);
    e.add_function("int", int);
    e.add_function("iif", iif);
    e
});

/// Applique un modèle. `None` : il ne s'applique pas à ce message.
fn render(template: &str, vars: Map<String, Value>) -> Option<String> {
    match ENV.render_str(template, Mini::from(Serde(vars))) {
        Ok(s) => Some(s.trim().to_string()),
        Err(e) => {
            tracing::debug!("mqtt : modèle « {template} » : {e}");
            None
        }
    }
}

/// Lit un message reçu.
pub fn read(template: &str, payload: &str) -> Option<String> {
    let mut vars = Map::from_iter([("value".to_string(), Value::from(payload))]);
    if let Ok(v) = serde_json::from_str::<Value>(payload) {
        vars.insert("value_json".into(), v);
    }
    render(template, vars).filter(|s| !s.is_empty())
}

/// Écrit un message à envoyer.
pub fn write(template: &str, vars: Map<String, Value>) -> Option<String> {
    render(template, vars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_seen_in_the_wild_are_read() {
        for (t, p, want) in [
            ("{{ value_json.temperature }}", r#"{"temperature":21.5}"#, Some("21.5")),
            ("{{ value_json.temperature }}", r#"{"humidity":40}"#, None),
            ("{{ value_json['ENERGY'].Power }}", r#"{"ENERGY":{"Power":45}}"#, Some("45")),
            ("{{ value_json.a.b.c }}", r#"{"x":1}"#, None),
            ("{{ (value | float / 10) | round(1) }}", "215", Some("21.5")),
            ("{{ value | int(0) + 1 }}", "abc", Some("1")),
            ("{{ value | float(default=2) }}", "abc", Some("2")),
            ("{% if value_json.state == 'ON' %}on{% else %}off{% endif %}", r#"{"state":"ON"}"#, Some("on")),
            ("{{ value_json.contact }}", r#"{"contact":true}"#, Some("True")),
            ("{{ 'ON' if value_json.x > 3 else 'OFF' }}", r#"{"x":4}"#, Some("ON")),
            ("{{ value.split(',')[1] }}", "a,b", Some("b")),
            ("{{ value_json.get('x', 7) }}", r#"{"y":1}"#, Some("7")),
            ("{{ value_json.x | is_defined }}", r#"{"x":3}"#, Some("3")),
            ("{{ fonction_inconnue() }}", "1", None),
            ("{% for i in range(100000000) %}x{% endfor %}", "1", None),
        ] {
            assert_eq!(read(t, p).as_deref(), want, "{t}");
        }
        let vars = Map::from_iter([("value".to_string(), Value::from(12))]);
        assert_eq!(write(r#"{"seuil": {{ value }}}"#, vars).as_deref(), Some(r#"{"seuil": 12}"#));
    }

    #[test]
    fn endless_or_broken_templates_give_nothing() {
        let t = std::time::Instant::now();
        for t in ["{% for i in range(99999) %}{% for j in range(99999) %}x{% endfor %}{% endfor %}", "{{ 'x' * 999999999 }}", "{{ value_json | round(-999999) }}", "{{ value | int | multiply(1e308) }}", "{{ value[99:1] }}", "{{ value_json['a'][-9] }}"] {
            read(t, r#"{"a":[1]}"#);
            read(t, "99999999999999999999");
        }
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "{:?}", t.elapsed());
        crate::noise::damaged_text(&["{{ value_json.t | float(0) | round(1) if value_json.t is defined else 'x' }}"], |t| drop(read(t, r#"{"t":21.5}"#)));
    }
}
