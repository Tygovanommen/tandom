// "Fill in the form": the body of an async function that BrowserPanel::fill_form runs, in a JavaScript
// world of its own. It puts test data in the fields of a form, of one John or Jane Doe who lives in
// one place, and only from the lists below: nothing is asked of a model or a server.
//
// What a field is for comes from its `autocomplete`, label, placeholder, name and type, in English and
// Dutch. What the user filled in stays; what this filled in before is made up again. Search boxes,
// captchas, codes, files and fields nobody can see (traps for bots) are left alone. The form is not
// sent. Answers JSON: how many fields it filled in and with what, the password it used, and the
// required fields that are left.
//
// In front of it comes `ask`: `selector`, the form an agent wants filled in, and `pause`, the
// milliseconds between two fields, so that a recording shows them one by one.

// What was filled in before in this page, with the value it got. Not a WeakMap: WebKit may drop the
// script's side of a field that is still there.
var before = globalThis.tandomFilled = globalThis.tandomFilled || new Map();
before.forEach(function (value, el) { if (!el.isConnected) before.delete(el); });
// what was filled in now
var done = new Set();

var PASSWORD = 'Tandom-Test-123!';
var MAX_DEPTH = 20, MAX_FIELDS = 300, ROUNDS = 4, ROUND_WAIT = 300;

function any(list) { return list[Math.floor(Math.random() * list.length)]; }
function between(low, high) { return low + Math.floor(Math.random() * (high - low + 1)); }
function two(n) { return (n < 10 ? '0' : '') + n; }
function plain(text) {
    return String(text || '').normalize('NFD').replace(/[\u0300-\u036f]/g, '').toLowerCase().replace(/[^a-z0-9%]+/g, ' ').trim();
}

// ----- the page --------------------------------------------------------------------------------------

function above(el) { return el.parentElement || (el.getRootNode().host || null); }

function collect(root, found, depth) {
    if (!root || depth > MAX_DEPTH) return found;
    root.querySelectorAll('*').forEach(function (el) {
        if (/^(input|select|textarea)$/.test(el.localName)) found.push(el);
        if (el.shadowRoot) collect(el.shadowRoot, found, depth + 1);
        if (el.localName === 'iframe') {
            var inner = null;
            try { inner = el.contentDocument; } catch (e) {}
            collect(inner, found, depth + 1);
        }
    });
    return found;
}

// Whether the user can see it. A form keeps a trap for bots out of view in all kinds of ways.
function seen(el) {
    if (!el.getClientRects().length) return false;
    var box = el.getBoundingClientRect(), view = el.ownerDocument.defaultView;
    if (box.width < 4 || box.height < 4 || box.right + view.scrollX <= 0 || box.bottom + view.scrollY <= 0) return false;
    if (view.getComputedStyle(el).visibility !== 'visible') return false;
    for (var node = el; node; node = above(node)) {
        if (node.getAttribute('aria-hidden') === 'true') return false;
        var style = view.getComputedStyle(node);
        if (style.opacity === '0') return false;
        if (node !== el && style.overflow === 'hidden' && (node.clientHeight < 2 || node.clientWidth < 2) && style.display !== 'inline') return false;
    }
    return true;
}

// A drawn checkbox or list hides the real one and shows something in its place.
function reachable(el) {
    if (seen(el)) return true;
    if (el.type === 'checkbox' || el.type === 'radio') return Array.prototype.some.call(el.labels || [], seen);
    return el.localName === 'select' && /hidden-accessible/.test(el.className) && !!el.nextElementSibling && seen(el.nextElementSibling);
}

function textOf(el) {
    var copy = el.cloneNode(true);
    copy.querySelectorAll('select,textarea,script,style,button').forEach(function (part) { part.remove(); });
    return copy.textContent.replace(/\s+/g, ' ').trim().slice(0, 120);
}

function labelOf(el) {
    var root = el.getRootNode();
    var named = (el.getAttribute('aria-labelledby') || '').split(/\s+/).map(function (id) {
        var label = id && root.getElementById && root.getElementById(id);
        return label ? textOf(label) : '';
    }).join(' ').trim();
    var own = Array.prototype.map.call(el.labels || [], textOf).join(' ').trim();
    if (named || own || el.getAttribute('aria-label')) return own || named || el.getAttribute('aria-label');
    // a label that is next to it, but not tied to it
    for (var node = el.parentElement, up = 0; node && up < 3; node = node.parentElement, up++) {
        if (node.querySelectorAll('input:not([type=hidden]),select,textarea').length > 1) break;
        var near = node.querySelector('label,legend,th,dt') || (node.localName === 'tr' && node.cells[0]);
        if (near && textOf(near)) return textOf(near);
    }
    return '';
}

// ----- what a field is for ---------------------------------------------------------------------------

var AUTOCOMPLETE = {
    'name': 'fullname', 'given-name': 'firstname', 'additional-name': 'middlename', 'family-name': 'lastname', 'honorific-prefix': 'salutation', 'nickname': 'username',
    'username': 'username', 'email': 'email', 'new-password': 'password', 'current-password': 'password', 'one-time-code': 'leave', 'organization': 'company',
    'organization-title': 'job', 'street-address': 'address', 'address-line1': 'street', 'address-line2': 'address2', 'address-level1': 'region', 'address-level2': 'city',
    'country': 'country', 'country-name': 'country', 'postal-code': 'postcode', 'tel': 'phone', 'tel-national': 'phone', 'bday': 'birthdate', 'bday-day': 'birthday',
    'bday-month': 'birthmonth', 'bday-year': 'birthyear', 'sex': 'gender', 'url': 'website', 'cc-name': 'fullname', 'cc-number': 'card', 'cc-exp': 'cardexpiry',
    'cc-exp-month': 'cardmonth', 'cc-exp-year': 'cardyear', 'cc-csc': 'cvc'
};

// the first that fits wins, so the narrow ones come first
var KINDS = [
    ['leave', /captcha|honey ?pot|\bhp\b|bot field|are (a )?human|leave (this|it)?.*(blank|empty)|laat .*leeg|\b(search|zoek\w*)\b|\bquery\b|^q$|(verification|security|sms|one time|two factor|2fa|otp|verificatie|beveiligings|coupon|promo\w*|discount|gift ?card|voucher|korting\w*|cadeau\w*|invite|referral)( ?(code|bon|kaart))|kortingscode|\botp\b|\b(csrf|token)\b/],
    ['password', /passw|\bpwd\b|\bpass(phrase|code)?\b|wachtwoord/],
    ['email', /\be ?mail/],
    ['iban', /\biban\b|rekeningnummer|bank account|account number/],
    ['bic', /\b(bic|swift)\b/],
    ['cvc', /\b(cvc|cvv|csc|cvc2|cvv2)\b/],
    ['cardmonth', /\b(exp\w*|card|verval\w*) ?(month|maand|mm)\b/],
    ['cardyear', /\b(exp\w*|card|verval\w*) ?(year|jaar|yy|yyyy)\b/],
    ['cardexpiry', /\bexpir\w*|vervaldatum|\bmm yy\b|\bmm jj\b/],
    ['fullname', /(name on|cardholder|card holder|card ?name|kaarthouder|naam op|account holder|rekeninghouder|tenaamstelling)/],
    ['card', /card ?(number|no|nr)|cc ?(number|num)|credit ?card|kaartnummer/],
    ['vat', /\b(vat|btw)\b|tax (id|number)/],
    ['coc', /\bkvk\b|kamer van koophandel|chamber of commerce|\bcoc\b|(company|business) (registration|number)/],
    ['ssn', /\bbsn\b|burgerservicenummer/],
    ['firstname', /\b(first|given|fore) ?names?\b|\bfname\b|voorna(am|men)|roepnaam/],
    ['initials', /\binitials\b|voorletters?|initialen/],
    ['middlename', /\b(middle|additional) ?names?\b|tussenvoegsels?|\binfix\b/],
    ['lastname', /\b(last|family|sur) ?names?\b|\blname\b|achternaam|familienaam/],
    ['username', /\b(user|login|screen|display|nick) ?names?\b|\bhandle\b|gebruikersnaam|schermnaam|bijnaam/],
    ['thing', /\b(project|product|event|team|category|campaign|task|item|group|list) ?(name|title)\b|(project|product|evenement|categorie|team|groeps|taak)naam\b/],
    ['company', /\b(company|organi[sz]ation|business|employer)\b|\bbedrijf|organisatie|werkgever|onderneming/],
    ['job', /\b(job|function|occupation|profession|position)\b|functie|beroep/],
    ['department', /\bdepartment\b|\bafdeling\b/],
    ['salutation', /\bsalutation\b|aanhef|aanspreek|honorific|\bprefix\b/],
    ['gender', /\b(gender|sex)\b|geslacht/],
    ['birthday', /(birth|bday|geboorte|\bdob) ?(day|dag|dd)\b/],
    ['birthmonth', /(birth|bday|geboorte|\bdob) ?(month|maand|mm)\b/],
    ['birthyear', /(birth|bday|geboorte|\bdob) ?(year|jaar|yyyy)\b|year of birth/],
    ['birthdate', /birth|\bdob\b|\bbday\b|geboorte/],
    ['age', /\bage\b|leeftijd/],
    ['phone', /phone|\b(tel|mobile|gsm|fax)\b|telefoon|mobiel/],
    ['website', /\b(website|homepage|url|web ?site|webpage|site|link)\b/],
    ['postcode', /\b(zip|postal|post) ?(code)?\b|postcode/],
    ['addition', /\b(house|huis) ?(number|nummer|nr) ?(addition|suffix|toevoeging|ext)|toevoeging|\b(addition|suffix)\b/],
    ['housenumber', /\b(house|building|street) ?(number|no|nr)\b|huis ?(nummer|nr)|^(number|nummer|nr|no)$/],
    ['address2', /address ?(line)? ?2|adres ?(regel)? ?2|apartment|\b(apt|suite|unit|floor)\b/],
    ['city', /\b(city|town|locality)\b|woonplaats|^plaats$|\bplaatsnaam\b|\bstad\b|\bgemeente\b/],
    ['region', /\b(state|province|region|county)\b|provincie|\bregio\b/],
    ['country', /\b(country|nationality)\b|\bland\b|nationaliteit/],
    ['street', /\bstreet\b|straat(naam)?\b|address ?(line)? ?1|adres ?(regel)? ?1/],
    ['address', /\b(address|adres)\b|\b\w+adres\b/],
    ['percentage', /percent|\bprocent|%/],
    ['price', /\b(price|amount|budget|cost|salary|total|fee|income|revenue)\b|prijs|bedrag|kosten|salaris|omzet|inkomen/],
    ['quantity', /\b(quantity|qty|count|guests|persons|people|seats|tickets)\b|aantal|personen|stuks/],
    ['weight', /\bweight\b|gewicht/],
    ['height', /\b(height|length)\b|lengte|hoogte/],
    ['enddate', /\b(end|until|to|return|check ?out|departure|due)\b.*\b(date|day)\b|\b(date|day)\b.*\b(end|until|to)\b|eind ?datum|einddatum|\b(datum tot|tot datum|vertrek)/],
    ['endtime', /\b(end|closing) ?time\b|eind ?tijd|\btijd tot\b/],
    ['date', /\b(date|datum)\b|\w+datum\b|\b(arrival|check ?in)\b|\baankomst\b/],
    ['time', /\b(time|tijd|tijdstip)\b|\w+tijd\b/],
    ['year', /\b(year|jaar|bouwjaar)\b/],
    ['colour', /\bcolou?r\b|\bkleur\b/],
    ['subject', /\bsubject\b|onderwerp|\btopic\b/],
    ['message', /\b(message|comments?|remarks?|notes?|description|bio|about|question|feedback|review|motivation|summary|content|body|explanation|reason)\b|bericht|opmerking|omschrijving|beschrijving|toelichting|vraag|motivatie|samenvatting|notitie|reden/],
    ['fullname', /^((your|full|contact|customer|uw|je|jouw|volledige) )*(name|naam)( (required|verplicht|optional|optioneel))?$|\bfull ?name\b|volledige naam|voor en achternaam|first and last name|contact ?(person|persoon)/],
    ['title', /\b(title|titel|name|naam)\b|\w+naam\b/]
];

function kindIn(text) {
    text = plain(text);
    var found = text && KINDS.find(function (kind) { return kind[1].test(text); });
    return found ? found[0] : null;
}

function kindOf(el) {
    var auto = (el.getAttribute('autocomplete') || '').toLowerCase().split(/\s+/).pop();
    if (AUTOCOMPLETE[auto]) return AUTOCOMPLETE[auto];
    var type = el.type, name = [el.name, el.id].filter(Boolean);
    if (type === 'password') return 'password';
    if (type === 'search' || el.getAttribute('role') === 'searchbox') return 'leave';
    // "firstName" is two words
    var named = name.reduce(function (kind, text) { return kind || kindIn(text.replace(/([a-z])([A-Z])/g, '$1 $2')); }, null);
    var said = kindIn(labelOf(el)) || kindIn(el.placeholder) || kindIn(el.title);
    if (said === 'leave' || named === 'leave') return 'leave';
    if (type === 'email') return 'email';
    if (type === 'tel' && !/^(card|cvc|iban|postcode|housenumber|ssn)/.test(said || named || '')) return 'phone';
    if (type === 'url') return 'website';
    // "Name" says less than company[name]
    if (said && !(/^(fullname|title|housenumber|address)$/.test(said) && named && !/^(fullname|title)$/.test(named))) return said;
    if (named) return named;
    return /^[\w.+-]+@[\w-]+\.\w+$/.test(el.placeholder || '') ? 'email' : null;
}

// ----- the data --------------------------------------------------------------------------------------

var PLACES = {
    // public buildings: a form that looks up a postcode with a house number finds these
    nl: [
        { street: 'Museumstraat', number: '1', postcode: '1071 XX', city: 'Amsterdam', region: ['Noord-Holland', 'North Holland', 'NH'] },
        { street: 'Coolsingel', number: '40', postcode: '3011 AD', city: 'Rotterdam', region: ['Zuid-Holland', 'South Holland', 'ZH'] },
        { street: 'Spui', number: '70', postcode: '2511 BT', city: 'Den Haag', region: ['Zuid-Holland', 'South Holland', 'ZH'] },
        { street: 'Stadsplateau', number: '1', postcode: '3521 AZ', city: 'Utrecht', region: ['Utrecht', 'UT'] },
        { street: 'Stadhuisplein', number: '1', postcode: '5611 EM', city: 'Eindhoven', region: ['Noord-Brabant', 'North Brabant', 'NB'] },
        { street: 'Grote Markt', number: '1', postcode: '9712 HN', city: 'Groningen', region: ['Groningen', 'GR'] }
    ],
    en: [
        { street: 'Fifth Avenue', number: '350', postcode: '10118', city: 'New York', region: ['New York', 'NY'], area: '212' },
        { street: 'South Wacker Drive', number: '233', postcode: '60606', city: 'Chicago', region: ['Illinois', 'IL'], area: '312' },
        { street: 'Broad Street', number: '400', postcode: '98109', city: 'Seattle', region: ['Washington', 'WA'], area: '206' },
        { street: 'Montgomery Street', number: '600', postcode: '94111', city: 'San Francisco', region: ['California', 'CA'], area: '415' },
        { street: 'Boylston Street', number: '700', postcode: '02116', city: 'Boston', region: ['Massachusetts', 'MA'], area: '617' }
    ]
};
// Everybody is John or Jane Doe and every text says that it is a test, so nobody takes what ends up in
// a database or a mailbox for a real customer.
var MESSAGE = ['This is a test entry, filled in automatically.', 'It can be deleted.', 'No reply is needed.'];
var COLOURS = ['Blue', 'Blauw', 'Green', 'Groen', 'Red', 'Rood'];
var COUNTRIES = {
    nl: ['Nederland', 'Netherlands', 'The Netherlands', 'Nederlandse', 'Dutch', 'Holland', 'NL', 'NLD'],
    en: ['United States', 'United States of America', 'American', 'USA', 'US', 'Verenigde Staten']
};
var MONTHS = {
    nl: ['januari', 'februari', 'maart', 'april', 'mei', 'juni', 'juli', 'augustus', 'september', 'oktober', 'november', 'december'],
    en: ['january', 'february', 'march', 'april', 'may', 'june', 'july', 'august', 'september', 'october', 'november', 'december']
};
var GENDER = {
    woman: ['Mevrouw', 'Mevr', 'Mw', 'Mrs', 'Ms', 'Vrouw', 'Female', 'Woman', 'F', 'V'],
    man: ['De heer', 'Dhr', 'Heer', 'Mr', 'Man', 'Male', 'M']
};
var DUTCH = /naam\b|\b(adres|straat|huisnummer|woonplaats|plaats|telefoon\w*|wachtwoord|bericht|onderwerp|geboorte\w*|geslacht|bedrijf\w*|akkoord|aantal|verplicht|opmerking\w*)\b/;

function dutch(fields) {
    return /^nl/i.test(document.documentElement.lang) || /\.nl$/i.test(location.hostname) || fields.some(function (el) { return DUTCH.test(plain(labelOf(el) + ' ' + (el.placeholder || ''))); });
}

function invent(language) {
    // a form in Dutch gets an address and a phone number it takes; the rest is the same everywhere
    var woman = Math.random() < 0.5, now = new Date();
    var p = { language: language, place: any(PLACES[language]), gender: woman ? GENDER.woman : GENDER.man };
    p.first = woman ? 'Jane' : 'John';
    p.last = 'Doe';
    // tells the entries apart, where a name or an address may be used once
    p.number = between(1000, 99999);
    p.birth = new Date(now.getFullYear() - between(25, 60), between(0, 11), between(1, 28));
    p.age = now.getFullYear() - p.birth.getFullYear() - (now.getMonth() * 31 + now.getDate() < p.birth.getMonth() * 31 + p.birth.getDate() ? 1 : 0);
    p.start = new Date(now.getFullYear(), now.getMonth(), now.getDate() + between(7, 20), 10, 0);
    p.end = new Date(p.start.getFullYear(), p.start.getMonth(), p.start.getDate() + between(2, 7), 11, 0);
    p.mail = plain(p.first) + '.doe.test' + p.number + '@example.com';
    return p;
}

function iso(date) { return date.getFullYear() + '-' + two(date.getMonth() + 1) + '-' + two(date.getDate()); }

// a date in a plain text field, written as its placeholder or label shows
function written(date, el, language) {
    var shape = /\b([dmyj]{1,4})([-\/. ]+)([dmyj]{1,4})\2([dmyj]{1,4})\b/i.exec((el.placeholder || '') + ' ' + labelOf(el));
    var part = function (code) {
        var n = /d/i.test(code) ? date.getDate() : /m/i.test(code) ? date.getMonth() + 1 : date.getFullYear();
        return /[yj]/i.test(code) ? String(n).slice(code.length === 2 ? 2 : 0) : code.length > 1 ? two(n) : String(n);
    };
    if (shape) return [shape[1], shape[3], shape[4]].map(part).join(shape[2]);
    return language === 'nl' ? [part('dd'), part('mm'), part('yyyy')].join('-') : [part('mm'), part('dd'), part('yyyy')].join('/');
}

// What fits a kind of field, the best first. `others` are the kinds of the other fields.
function options(kind, p, el, others) {
    var place = p.place, nl = p.language === 'nl';
    var whole = function (date) { return [written(date, el, p.language), iso(date)]; };
    var street = nl ? place.street + ' ' + place.number : place.number + ' ' + place.street;
    var expires = new Date().getFullYear() + 3;
    switch (kind) {
        case 'fullname': return [p.first + ' ' + p.last];
        case 'firstname': return [p.first];
        case 'initials': return [p.first[0] + '.', p.first[0]];
        case 'middlename': return [el.required ? 'Test' : ''];
        case 'lastname': return [p.last];
        case 'username': return ['test' + p.number];
        case 'email': return [p.mail, 'test' + p.number + '@example.com'];
        case 'password': return [PASSWORD, 'Test123!', 'Test1234', '123456', '1234'];
        case 'company': return ['Test Company'];
        case 'job': return ['Tester'];
        case 'department': return ['Test department'];
        case 'salutation': case 'gender': return p.gender;
        case 'phone':
            var digits = nl ? ['0612345678', '+31612345678', '612345678', '06-12345678', '06 12345678'] : [place.area + '55501' + two(p.number % 100), '+1' + place.area + '55501' + two(p.number % 100), '(' + place.area + ') 555-01' + two(p.number % 100), place.area + '-555-01' + two(p.number % 100)];
            return /^\s*\+/.test(el.placeholder || '') ? [digits[1]].concat(digits) : digits;
        case 'website': return ['https://www.example.com', 'www.example.com', 'example.com'];
        case 'street': return [others.indexOf('housenumber') < 0 ? street : place.street];
        case 'address': return [el.localName === 'textarea' ? street + '\n' + (nl ? place.postcode + ' ' + place.city : place.city + ', ' + place.region[1] + ' ' + place.postcode) : others.indexOf('housenumber') < 0 ? street : place.street];
        case 'housenumber': return [place.number];
        // an address that is looked up has none
        case 'addition': return [el.required ? 'A' : ''];
        case 'address2': return ['2nd floor'];
        case 'postcode': return [place.postcode, place.postcode.replace(' ', '')];
        case 'city': return nl && place.city === 'Den Haag' ? [place.city, "'s-Gravenhage"] : [place.city];
        case 'region': return el.maxLength === 2 && place.region[1].length !== 2 ? [place.region[place.region.length - 1]] : place.region;
        case 'country': return COUNTRIES[p.language];
        // numbers made for examples and tests, none of them anybody's
        case 'iban': return ['NL91ABNA0417164300', 'NL91 ABNA 0417 1643 00'];
        case 'bic': return ['ABNANL2A'];
        case 'vat': return ['NL000099998B57'];
        case 'coc': return ['69599084'];
        case 'ssn': return ['111222333'];
        case 'card': return ['4242424242424242', '4242 4242 4242 4242'];
        case 'cardexpiry': return ['12/' + expires % 100, '12/' + expires, '12 / ' + expires % 100, '12' + expires % 100];
        case 'cardmonth': return ['12', 'december', 'dec'];
        case 'cardyear': return [String(expires), String(expires % 100)];
        case 'cvc': return ['123', '1234'];
        case 'birthdate': return whole(p.birth);
        case 'birthday': return [String(p.birth.getDate()), two(p.birth.getDate())];
        case 'birthmonth':
            var month = p.birth.getMonth(), named = [MONTHS.en[month], MONTHS.nl[month]];
            return [String(month + 1), two(month + 1)].concat(named, named.map(function (name) { return name.slice(0, 3); }));
        case 'birthyear': return [String(p.birth.getFullYear())];
        case 'age': return [String(p.age)];
        case 'date': return whole(p.start);
        case 'enddate': return whole(p.end);
        case 'time': return ['10:00'];
        case 'endtime': return ['11:00'];
        case 'year': return [String(new Date().getFullYear())];
        case 'percentage': return [String(5 * between(1, 10))];
        case 'price': return [String(5 * between(2, 50))];
        case 'quantity': return [String(between(1, 4))];
        case 'weight': return [String(between(55, 95))];
        case 'height': return [String(between(158, 195))];
        case 'colour': return COLOURS;
        case 'subject': return ['Test entry ' + p.number];
        case 'message': return el.localName === 'textarea' ? [MESSAGE.join(' '), MESSAGE[0], 'Test entry', 'Test'] : [MESSAGE[0], 'Test entry', 'Test'];
        default: return el.localName === 'textarea' ? [MESSAGE.join(' '), MESSAGE[0], 'Test entry', 'Test'] : ['Test entry ' + p.number, 'Test entry', 'Test'];
    }
}

// ----- what a field takes ----------------------------------------------------------------------------

// Text that fits the `pattern` of a field: the parts of a regular expression forms use. Null for
// one with more in it than that.
function fromPattern(source) {
    var at = 0;
    var ALL = 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789';
    var sets = { d: '0123456789', w: ALL, s: ' ' };
    function escaped() {
        var c = source[at++];
        if (sets[c]) return sets[c];
        if (/[a-zA-Z0-9]/.test(c)) throw 0;
        return c;
    }
    function set() {
        var not = source[at] === '^', chars = '';
        if (not) at++;
        while (source[at] !== ']') {
            if (at >= source.length) throw 0;
            var c = source[at++];
            if (c === '\\') { chars += escaped(); continue; }
            if (source[at] === '-' && source[at + 1] !== ']') {
                var end = source[at + 1];
                at += 2;
                if (end === '\\') end = source[at++];
                for (var n = c.charCodeAt(0); n <= end.charCodeAt(0) && n < 0x250; n++) chars += String.fromCharCode(n);
            } else chars += c;
        }
        at++;
        if (!not) return chars;
        return ALL.split('').filter(function (c) { return chars.indexOf(c) < 0; }).join('');
    }
    function times(make) {
        var range = /^(?:\{(\d+)(,?)(\d*)\}|([?*+]))\??/.exec(source.slice(at));
        if (!range) return make();
        at += range[0].length;
        var low = range[4] ? (range[4] === '+' ? 1 : 0) : Number(range[1]);
        var high = range[4] ? (range[4] === '?' ? 1 : low + 5) : range[3] ? Number(range[3]) : range[2] ? low + 3 : low;
        var out = '';
        for (var n = between(low, Math.min(high, low + 20)); n > 0; n--) out += make();
        return out;
    }
    function pick(chars) {
        if (!chars) throw 0;
        // letters and digits before signs
        var usual = chars.replace(/[^a-zA-Z0-9]/g, '');
        return function () { return any(usual || chars); };
    }
    function choice(depth) {
        var ways = [''];
        while (at < source.length && source[at] !== ')') {
            var c = source[at++], make;
            if (c === '|') { ways.push(''); continue; }
            if (c === '^' || c === '$') continue;
            if (c === '(') {
                if (source[at] === '?') {
                    if (source[at + 1] !== ':') throw 0;
                    at += 2;
                }
                var text = choice(depth + 1);
                if (source[at++] !== ')') throw 0;
                make = (function (text) { return function () { return text; }; })(text);
            } else make = pick(c === '[' ? set() : c === '\\' ? escaped() : c === '.' ? ALL : c);
            ways[ways.length - 1] += times(make);
        }
        if (source[at] === ')' && !depth) throw 0;
        return any(ways);
    }
    try { return choice(0); } catch (e) { return null; }
}

function number(el, given) {
    var high = el.max === '' ? null : Number(el.max), low = el.min !== '' ? Number(el.min) : high !== null && high >= 0 ? 0 : null;
    var step = el.step === 'any' ? 1 : Number(el.step) || 1, from = low === null ? Number(el.getAttribute('value')) || 0 : low;
    var n = given === null ? between(1, 100) : Number(given);
    var fits = function (n) { return (low === null || n >= low) && (high === null || n <= high); };
    if (!fits(n)) n = low !== null && high !== null ? low + Math.random() * (high - low) : low !== null ? low + step * between(0, 5) : high - step * between(0, 5);
    n = from + Math.round((n - from) / step) * step;
    if (!fits(n)) n += n < (low === null ? -Infinity : low) ? step : -step;
    return String(Number(n.toFixed(6)));
}

// WebKit has no field for a week, and makes it one for text. What is sent is the same.
function typeOf(el) {
    var asked = (el.getAttribute('type') || '').toLowerCase();
    return el.type === 'text' && /^(week|month)$/.test(asked) ? asked : el.type;
}

function week(date) {
    var day = new Date(Date.UTC(date.getFullYear(), date.getMonth(), date.getDate()));
    day.setUTCDate(day.getUTCDate() + 4 - (day.getUTCDay() || 7));
    return day.getUTCFullYear() + '-W' + two(Math.ceil(((day - Date.UTC(day.getUTCFullYear(), 0, 1)) / 86400000 + 1) / 7));
}

// The value for an input or a text area: the first that the field itself finds right.
function valueFor(el, kind, p, others) {
    var end = /^end/.test(kind || ''), day = kind === 'birthdate' ? p.birth : end ? p.end : p.start, time = end ? '11:00' : '10:00';
    var moment = { date: iso(day), 'datetime-local': iso(day) + 'T' + time, month: iso(day).slice(0, 7), week: week(day), time: time }[typeOf(el)];
    if (moment) {
        // all of these are in order as text
        if (el.max && moment > el.max) moment = el.max;
        if (el.min && moment < el.min) moment = el.min;
        return moment;
    }
    var list = options(kind, p, el, others).slice();
    if (el.type === 'number') return number(el, /^\d+$/.test(list[0]) ? list[0] : null);
    if (!kind && /^(numeric|decimal)$/.test(el.inputMode)) list = [String(between(1, 100))];
    if (list[0] === '' && !el.required) return '';
    var low = Math.max(el.minLength, 0), high = el.maxLength > 0 ? el.maxLength : Infinity;
    if (kind === 'password') {
        while (list[0].length < low) list[0] += '!';
    } else if (!kind || /^(message|title|subject)$/.test(kind)) {
        while (list[0].length < low) list[0] += ' ' + any(MESSAGE);
    }
    var fits = function (text) {
        if (text.length < low || text.length > high) return false;
        if (!el.pattern || el.localName !== 'input') return true;
        try { return new RegExp('^(?:' + el.pattern + ')$', 'v').test(text); } catch (e) {}
        try { return new RegExp('^(?:' + el.pattern + ')$', 'u').test(text); } catch (e) { return true; }
    };
    var right = list.find(fits);
    for (var n = 0; right === undefined && el.pattern && n < 20; n++) {
        var made = fromPattern(el.pattern);
        if (made === null) break;
        if (fits(made)) right = made;
    }
    return right === undefined ? list[0].slice(0, high).trim() : right;
}

// ----- filling in ------------------------------------------------------------------------------------

function fire(el, name, kind, init) {
    var Kind = el.ownerDocument.defaultView[kind];
    el.dispatchEvent(new Kind(name, Object.assign({ bubbles: true, composed: true }, init)));
}

// As if it was typed and the user went on to the next field, which is when many forms check it. It
// does not get the focus: a date field would open its calendar.
function put(el, value) {
    fire(el, 'focusin', 'FocusEvent');
    el.value = value;
    fire(el, 'input', 'InputEvent', { inputType: 'insertText', data: value });
    fire(el, 'change', 'Event');
    fire(el, 'blur', 'FocusEvent', { bubbles: false });
    fire(el, 'focusout', 'FocusEvent');
}

var NOTHING = /^$|^[-–—.… ]+$|^[-–— ]*(choose|select|pick|please|make a choice|kies|selecteer|maak een keuze)\b/i;
function real(option) {
    var group = option.parentElement;
    return !option.disabled && !(group.localName === 'optgroup' && group.disabled) && option.value !== '' && !NOTHING.test(option.text.trim());
}

// one of `list` that is called as one of `names`, else any
function called(list, names, textsOf) {
    for (var n = 0; n < names.length; n++) {
        var want = plain(names[n]);
        var found = want && list.find(function (one) { return textsOf(one).some(function (text) { return plain(text) === want; }); });
        if (found) return found;
    }
    var usual = list.filter(function (one) { return !/\b(other|anders|overig\w*|namelijk)\b/i.test(textsOf(one).join(' ')); });
    return any(usual.length ? usual : list);
}

function choose(el, kind, p, others) {
    var list = Array.prototype.filter.call(el.options, real);
    if (!list.length) return false;
    var option = called(list, kind ? options(kind, p, el, others) : [], function (o) { return [o.text, o.value]; });
    if (el.multiple) option.selected = true;
    else el.value = option.value, option.selected = true;
    fire(el, 'input', 'Event');
    fire(el, 'change', 'Event');
    fire(el, 'blur', 'FocusEvent', { bubbles: false });
    fire(el, 'focusout', 'FocusEvent');
    return true;
}

var AGREE = /\b(terms|conditions|privacy|agree|accept|consent|voorwaarden|akkoord|accepteer|toestemming|ga ermee|avg|gdpr)\b/;
var COOKIES = '[id*=cookie i],[class*=cookie i],[id*=onetrust i],[id*=consent-banner i],[class*=consent-banner i],[id*=usercentrics i]';

function siblings(el, fields) {
    return fields.filter(function (other) { return el === other || el.name && other.type === el.type && other.name === el.name && other.form === el.form && other.getRootNode() === el.getRootNode(); });
}

// Whether there is something to fill in: it is empty, or has what was made up before.
function open(el, fields) {
    // a list that got other options since, as the provinces of another country, has nothing chosen
    if (done.has(el)) return el.type === 'select-one' && !(el.selectedOptions.length && real(el.selectedOptions[0]));
    if (el.type === 'radio') return !siblings(el, fields).some(function (one) { return one.checked || done.has(one); });
    if (el.type === 'checkbox') {
        if (el.checked) return false;
        var group = siblings(el, fields);
        // of a list one, of the others only what has to be on
        if (group.length > 1) return !group.some(function (one) { return one.checked || done.has(one); });
        return el.required || el.getAttribute('aria-required') === 'true' || AGREE.test(plain(labelOf(el)));
    }
    if (before.get(el) === el.value && el.value !== '') return true;
    if (el.localName === 'select') {
        if (el.multiple) return !el.selectedOptions.length;
        return !el.selectedOptions.length || !real(el.selectedOptions[0]);
    }
    return el.value === '';
}

var TYPES = /^(text|email|tel|url|password|number|date|datetime-local|month|week|time|textarea|select-one|select-multiple|checkbox|radio|search)$/;
function usable(el) {
    return TYPES.test(el.type) && !el.matches(':disabled') && !el.readOnly && !el.closest(COOKIES) && reachable(el);
}

// The form with the cursor in it, else the dialog in front, else all of the page.
function scope() {
    var focused = document.activeElement;
    while (focused && focused.shadowRoot && focused.shadowRoot.activeElement) focused = focused.shadowRoot.activeElement;
    var front = Array.prototype.filter.call(document.querySelectorAll('dialog[open],[role=dialog],[role=alertdialog],[aria-modal=true]'), seen).pop();
    var places = [focused && focused !== document.body && focused.closest('form,dialog,[role=dialog]'), front];
    return places.find(function (place) {
        return place && inside(place).some(function (el) { return usable(el) && kindOf(el) !== 'leave'; });
    }) || document;
}
function inside(place) {
    var found = collect(place, [], 0);
    // fields outside the form that belong to it
    if (place.localName === 'form') Array.prototype.forEach.call(place.elements, function (el) { if (/^(input|select|textarea)$/.test(el.localName) && found.indexOf(el) < 0) found.push(el); });
    return found;
}

// Lets the page run. Not with a timer, which takes a second each in a tab out of view.
function turn() {
    return new Promise(function (resolve) {
        var channel = new MessageChannel();
        channel.port1.onmessage = function () { channel.port1.close(); resolve(); };
        channel.port2.postMessage(0);
    });
}
function wait(ms) { return new Promise(function (resolve) { setTimeout(resolve, ms); }); }

var place = scope();
if (ask.selector) {
    try { place = document.querySelector(ask.selector); } catch (e) { place = null; }
    if (!place) return JSON.stringify({ error: 'Nothing on the page fits the selector ' + ask.selector + '.' });
    // a field or a button stands for its form
    if (/^(input|select|textarea|button)$/.test(place.localName)) place = place.form || place.parentElement;
}
var person = null, password = '', said = new Map();

for (var round = 0; round < ROUNDS; round++) {
    // a choice can bring more fields, or the options of the next list
    if (round) await wait(ROUND_WAIT);
    if (place !== document && !place.isConnected) break;
    var fields = inside(place).filter(usable).slice(0, MAX_FIELDS);
    var kinds = new Map(fields.map(function (el) { return [el, kindOf(el)]; })), others = Array.from(kinds.values());
    person = person || invent(dutch(fields) ? 'nl' : 'en');
    var count = 0;
    for (var el of fields) {
        var kind = kinds.get(el);
        if (!el.isConnected || kind === 'leave' || !open(el, fields) || !usable(el)) continue;
        if (el.type === 'radio' || el.type === 'checkbox') {
            var group = siblings(el, fields), named = kindIn(el.name);
            var one = group.length > 1 ? called(group, named ? options(named, person, el, others) : [], function (o) { return [labelOf(o), o.value]; }) : el;
            one.click();
            done.add(one);
            if (!one.checked) continue;
            said.set(one, labelOf(one) || one.value);
        } else if (el.localName === 'select') {
            if (!choose(el, kind, person, others)) continue;
            done.add(el);
            before.set(el, el.value);
            said.set(el, el.selectedOptions[0] ? el.selectedOptions[0].text.trim() : el.value);
        } else {
            var value = valueFor(el, kind, person, others);
            // nothing to say here, as for a middle name; what was made up before still goes
            if (value === '' && el.value === '') continue;
            put(el, value);
            done.add(el);
            before.set(el, el.value);
            said.set(el, el.value);
            if (kind === 'password') password = el.value;
        }
        count++;
        // the page takes each in before the next: one that keeps the form as a whole would lose them
        await (ask.pause ? wait(ask.pause) : turn());
    }
    if (round && !count) break;
}

var left = [];
inside(place).forEach(function (el) {
    var must = el.required || el.getAttribute('aria-required') === 'true';
    if (!must || el.matches(':disabled') || el.closest(COOKIES) || !reachable(el)) return;
    var empty = el.type === 'checkbox' ? !el.checked : el.type === 'radio' ? !el.validity.valid : el.value === '';
    var name = labelOf(el) || el.placeholder || el.name || el.localName;
    if ((empty || !el.validity.valid && !el.validity.customError) && left.indexOf(name) < 0) left.push(name);
});
var report = Array.from(said, function (one) {
    var el = one[0], box = el.type === 'checkbox' || el.type === 'radio';
    return [(box ? el.name : labelOf(el) || el.placeholder || el.name || el.id) || el.type, one[1]];
});
return JSON.stringify({ filled: said.size, password: password, left: left, fields: report });
