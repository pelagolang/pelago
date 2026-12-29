"""Writes system/x509_limbo.pel and .out from x509-limbo's limbo.json (Apache-2.0)."""
import json,sys,datetime,pathlib
d={c['id']:c for c in json.load(open(sys.argv[1]))['testcases']}
ids=['rfc5280::nc::intermediate-with-san-rejected-by-root-nc','rfc5280::nc::intermediate-with-san-rejected-by-intermediate-nc',
 'rfc5280::nc::intermediate-with-own-nc-rejected-by-issuer-nc','rfc5280::nc::intermediate-san-within-own-excluded-subtrees',
 'rfc5280::nc::permitted-empty-sequence-excluded-nonempty','rfc5280::nc::not-allowed-in-ee-critical',
 'rfc5280::leaf-ku-keycertsign','webpki::forbidden-weak-rsa-in-leaf']
ids+=['rfc5280::crl::'+n for n in ['revoked-certificate-with-crl','certificate-not-on-crl','certificate-serial-on-crl-different-issuer',
 'issuer-missing-crlsign','crl-wrong-signing-key','crl-unknown-critical-extension','next-update-in-past']]
out=['/// Cases from x509-limbo (github.com/C2SP/x509-limbo, Apache-2.0), written by gen_x509.py.','import std.time','import std.x509','',
 'fn judge(label: str, leaf: str, others: str, trusted: str, lists: str, at: int, name: str) -> void ! x509.x509_error {',
 '    var chain = x509.parsePem(leaf)?','    if !others.isEmpty() {','        for c of x509.parsePem(others)? { chain.push!(copy c) }','    }',
 '    var set = x509.roots.empty()','    set.addPem!(trusted)?',
 '    if !lists.isEmpty() { set.addCrlPem!(lists)? }',
 '    x509.verify(chain, set, name, time.fromUnix(at), x509.usage.server)?','    print(label, "accepted")','}','','fn main() {']
want=[]
for i in ids:
    c=d[i]; short=i.split('::')[-1]
    t=c['validation_time']
    at=int(datetime.datetime.fromisoformat(t.replace('Z','+00:00')).timestamp()) if t else 1800000000
    q=lambda v:json.dumps('\n'.join(v))
    n=c['expected_peer_name']
    out+=[f'    switch judge("{short}:", {q([c["peer_certificate"]])}, {q(c["untrusted_intermediates"])}, {q(c["trusted_certs"])}, {q(c.get("crls") or [])}, {at}, "{n["value"] if n else ""}") {{',
      '        case ok(_): {}',f'        case err(_): print("{short}:", "refused")','    }']
    want.append(f'{short}: '+('accepted' if c['expected_result']=='SUCCESS' else 'refused'))
out.append('}')
p=pathlib.Path(__file__).parent/'system'
(p/'x509_limbo.pel').write_text('\n'.join(out)+'\n'); (p/'x509_limbo.out').write_text('\n'.join(want)+'\n')
