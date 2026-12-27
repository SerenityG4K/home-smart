//! Octets abîmés, pour les tests : tout ce qui vient du réseau ou d'une radio peut être faux, coupé ou
//! fait exprès. Aucun lecteur ne doit s'arrêter dessus : une seule panique arrête le serveur.

/// Suite au hasard, toujours la même : un échec se retrouve à l'identique.
pub struct Dice(u64);

impl Dice {
    pub fn new() -> Self {
        Dice(0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// Un nombre de 0 à `n` exclu.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    /// Les valeurs qui font déraper une longueur ou un genre reviennent plus souvent que les autres.
    pub fn byte(&mut self) -> u8 {
        match self.below(4) {
            0 => [0, 1, 0x7F, 0x80, 0xFE, 0xFF][self.below(6)],
            _ => self.next() as u8,
        }
    }

    pub fn bytes(&mut self, most: usize) -> Vec<u8> {
        (0..self.below(most + 1)).map(|_| self.byte()).collect()
    }

    fn damage(&mut self, m: &mut Vec<u8>) {
        for _ in 0..1 + self.below(4) {
            let (a, b) = (self.below(m.len() + 1), self.below(m.len() + 1));
            let (a, b) = (a.min(b), a.max(b));
            match self.below(5) {
                0 => drop(m.drain(a..b)),
                1 => {
                    let again = m[a..b].to_vec();
                    m.splice(a..a, again);
                }
                2 => {
                    let extra = self.bytes(8);
                    m.splice(a..a, extra);
                }
                _ if a < m.len() => m[a] = self.byte(),
                _ => {}
            }
            m.truncate(4096);
        }
    }
}

/// Montre le message fautif quand un lecteur s'arrête dessus.
struct Shown<'a>(&'a [u8]);

impl Drop for Shown<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("message fautif : {:02x?}\n= {:?}", self.0, String::from_utf8_lossy(self.0));
        }
    }
}

/// Donne à `read` chaque vrai message coupé partout, puis abîmé au hasard, puis du pur hasard.
pub fn damaged(real: &[&[u8]], mut read: impl FnMut(&[u8])) {
    let mut read = |m: &[u8]| {
        let _shown = Shown(m);
        read(m);
    };
    let mut dice = Dice::new();
    for m in real {
        for n in 0..=m.len() {
            read(&m[..n]);
            read(&m[n..]);
        }
        for i in 0..m.len() {
            for b in [0, 1, 0x7F, 0x80, 0xFF] {
                let mut m = m.to_vec();
                m[i] = b;
                read(&m);
            }
        }
        for _ in 0..4000 {
            let mut m = m.to_vec();
            dice.damage(&mut m);
            read(&m);
        }
    }
    for _ in 0..8000 {
        read(&dice.bytes(300));
    }
}

/// Même chose pour un lecteur de texte.
pub fn damaged_text(real: &[&str], mut read: impl FnMut(&str)) {
    let real: Vec<&[u8]> = real.iter().map(|t| t.as_bytes()).collect();
    damaged(&real, |m| read(&String::from_utf8_lossy(m)));
}

/// Un vrai message JSON dont chaque valeur, à son tour, est absente ou devient absurde.
pub fn damaged_json(real: &serde_json::Value, mut read: impl FnMut(&serde_json::Value)) {
    use serde_json::{json, Value};
    fn places(v: &Value, at: String, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => m.iter().for_each(|(k, v)| places(v, format!("{at}/{}", k.replace('~', "~0").replace('/', "~1")), out)),
            Value::Array(a) => a.iter().enumerate().for_each(|(i, v)| places(v, format!("{at}/{i}"), out)),
            _ => {}
        }
        out.push(at);
    }
    let odd = [json!(null), json!(true), json!(""), json!("é%"), json!("NaN"), json!(-1), json!(0), json!(u64::MAX), json!(i64::MIN), json!(1e308), json!([]), json!({}), json!([[]]), json!(["é", -1, null])];
    let mut all = Vec::new();
    places(real, String::new(), &mut all);
    for at in all {
        for o in &odd {
            let mut m = real.clone();
            *m.pointer_mut(&at).unwrap() = o.clone();
            let text = m.to_string();
            let _shown = Shown(text.as_bytes());
            read(&m);
        }
    }
}
