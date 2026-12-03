// URL Pattern Standard: URLPattern (tokenizer, pattern parser, regular
// expression and pattern string generation, constructor string parser,
// URLPatternInit processing with URL-based canonicalization, exec/test).
(function (bindings, exports) {
  'use strict';
  const { g, defineProperty } = bindings;
  const URLC = g.URL, RegExpC = RegExp;
  const define = (name, value) => defineProperty(exports, name, { value, writable: true, configurable: true });

  const COMPONENTS = ['protocol', 'username', 'password', 'hostname', 'port', 'pathname', 'search', 'hash'];
  const SPECIAL = { 'ftp': '21', 'file': '', 'http': '80', 'https': '443', 'ws': '80', 'wss': '443' };
  const FULL_WILDCARD = '.*';
  const ID_START = /[$_\p{ID_Start}]/u, ID_CONTINUE = /[$‌‍\p{ID_Continue}]/u;
  const typeError = (msg) => new TypeError(msg);

  const toUSV = (v) => String(v).toWellFormed ? String(v).toWellFormed() : String(v).replace(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g, '�');

  // ------------------------------------------------------------ tokenizer
  function validNameCodePoint(cp, first) {
    return (first ? ID_START : ID_CONTINUE).test(cp);
  }
  const isASCII = (cp) => cp.codePointAt(0) <= 0x7f;

  function tokenize(input, strict) {
    const cps = Array.from(input);
    const tokens = [];
    let index = 0;
    const add = (type, next, valueStart, valueLength) => {
      tokens.push({ type, index, value: cps.slice(valueStart, valueStart + valueLength).join('') });
      index = next;
    };
    const addDefault = (type, next, valuePos) => add(type, next, valuePos, next - valuePos);
    const error = (next, valuePos) => {
      if (strict) throw typeError('Invalid pattern');
      addDefault('invalid-char', next, valuePos);
    };
    while (index < cps.length) {
      const cp = cps[index];
      let next = index + 1;
      if (cp === '*') { addDefault('asterisk', next, index); continue; }
      if (cp === '+' || cp === '?') { addDefault('other-modifier', next, index); continue; }
      if (cp === '\\') {
        if (index === cps.length - 1) { error(next, index); continue; }
        const escaped = next;
        next++;
        add('escaped-char', next, escaped, next - escaped);
        continue;
      }
      if (cp === '{') { addDefault('open', next, index); continue; }
      if (cp === '}') { addDefault('close', next, index); continue; }
      if (cp === ':') {
        let pos = next;
        const start = pos;
        while (pos < cps.length && validNameCodePoint(cps[pos], pos === start)) pos++;
        if (pos <= start) { error(start, index); continue; }
        add('name', pos, start, pos - start);
        continue;
      }
      if (cp === '(') {
        let depth = 1, pos = next, failed = false;
        const start = pos;
        while (pos < cps.length) {
          const c = cps[pos];
          if (!isASCII(c)) { error(start, index); failed = true; break; }
          if (pos === start && c === '?') { error(start, index); failed = true; break; }
          if (c === '\\') {
            if (pos === cps.length - 1) { error(start, index); failed = true; break; }
            if (!isASCII(cps[pos + 1])) { error(start, index); failed = true; break; }
            pos += 2;
            continue;
          }
          if (c === ')') {
            depth--;
            if (depth === 0) { pos++; break; }
          } else if (c === '(') {
            depth++;
            if (pos === cps.length - 1) { error(start, index); failed = true; break; }
            if (cps[pos + 1] !== '?') { error(start, index); failed = true; break; }
          }
          pos++;
        }
        if (failed) continue;
        if (depth !== 0) { error(start, index); continue; }
        const length = pos - start - 1;
        if (length === 0) { error(start, index); continue; }
        add('regexp', pos, start, length);
        continue;
      }
      addDefault('char', next, index);
    }
    addDefault('end', index, index);
    return tokens;
  }

  // ------------------------------------------------------------ parser
  const escapeRegexp = (s) => s.replace(/[.+*?^${}()[\]|/\\]/g, '\\$&');
  const escapePattern = (s) => s.replace(/[+*?:{}()\\]/g, '\\$&');
  const segmentWildcard = (options) => '[^' + escapeRegexp(options.delimiter) + ']+?';
  const modifierString = (m) => m === 'zero-or-more' ? '*' : m === 'optional' ? '?' : m === 'one-or-more' ? '+' : '';

  function parsePattern(input, options, encode) {
    const tokens = tokenize(input, true);
    const wildcard = segmentWildcard(options);
    const parts = [];
    let pending = '', index = 0, nextNumericName = 0;
    const tryConsume = (type) => {
      const t = tokens[index];
      if (t.type !== type) return null;
      index++;
      return t;
    };
    const tryModifier = () => tryConsume('other-modifier') || tryConsume('asterisk');
    const tryRegexpOrWildcard = (name) => {
      const t = tryConsume('regexp');
      if (!name && !t) return tryConsume('asterisk');
      return t;
    };
    const consumeRequired = (type) => {
      const t = tryConsume(type);
      if (!t) throw typeError('Invalid pattern: expected ' + type);
      return t;
    };
    const consumeText = () => {
      let result = '';
      for (;;) {
        const t = tryConsume('char') || tryConsume('escaped-char');
        if (!t) return result;
        result += t.value;
      }
    };
    const flushPending = () => {
      if (pending === '') return;
      const value = encode(pending);
      pending = '';
      parts.push({ type: 'fixed-text', value, modifier: 'none', name: '', prefix: '', suffix: '' });
    };
    const addPart = (prefix, nameToken, regexpToken, suffix, modifierToken) => {
      let modifier = 'none';
      if (modifierToken) modifier = modifierToken.value === '?' ? 'optional' : modifierToken.value === '*' ? 'zero-or-more' : 'one-or-more';
      if (!nameToken && !regexpToken && modifier === 'none') { pending += prefix; return; }
      flushPending();
      if (!nameToken && !regexpToken) {
        if (prefix === '') return;
        parts.push({ type: 'fixed-text', value: encode(prefix), modifier, name: '', prefix: '', suffix: '' });
        return;
      }
      let value;
      if (!regexpToken) value = wildcard;
      else if (regexpToken.type === 'asterisk') value = FULL_WILDCARD;
      else value = regexpToken.value;
      let type = 'regexp';
      if (value === wildcard) { type = 'segment-wildcard'; value = ''; }
      else if (value === FULL_WILDCARD) { type = 'full-wildcard'; value = ''; }
      let name = '';
      if (nameToken) name = nameToken.value;
      else if (regexpToken) name = String(nextNumericName++);
      if (parts.some((p) => p.name === name)) throw typeError('Duplicate group name ' + name);
      parts.push({ type, value, modifier, name, prefix: encode(prefix), suffix: encode(suffix) });
    };
    while (index < tokens.length) {
      const charToken = tryConsume('char');
      const nameToken = tryConsume('name');
      const regexpToken = tryRegexpOrWildcard(nameToken);
      if (nameToken || regexpToken) {
        let prefix = charToken ? charToken.value : '';
        if (prefix !== '' && prefix !== options.prefix) { pending += prefix; prefix = ''; }
        flushPending();
        addPart(prefix, nameToken, regexpToken, '', tryModifier());
        continue;
      }
      const fixed = charToken || tryConsume('escaped-char');
      if (fixed) { pending += fixed.value; continue; }
      if (tryConsume('open')) {
        const prefix = consumeText();
        const name = tryConsume('name');
        const regexp = tryRegexpOrWildcard(name);
        const suffix = consumeText();
        consumeRequired('close');
        addPart(prefix, name, regexp, suffix, tryModifier());
        continue;
      }
      flushPending();
      consumeRequired('end');
    }
    return parts;
  }

  function generateRegexp(parts, options) {
    let result = '^';
    const names = [];
    for (const part of parts) {
      if (part.type === 'fixed-text') {
        if (part.modifier === 'none') result += escapeRegexp(part.value);
        else result += '(?:' + escapeRegexp(part.value) + ')' + modifierString(part.modifier);
        continue;
      }
      names.push(part.name);
      let value = part.value;
      if (part.type === 'segment-wildcard') value = segmentWildcard(options);
      else if (part.type === 'full-wildcard') value = FULL_WILDCARD;
      const mod = modifierString(part.modifier);
      if (part.prefix === '' && part.suffix === '') {
        if (part.modifier === 'none' || part.modifier === 'optional') result += '(' + value + ')' + mod;
        else result += '((?:' + value + ')' + mod + ')';
        continue;
      }
      const prefix = escapeRegexp(part.prefix), suffix = escapeRegexp(part.suffix);
      if (part.modifier === 'none' || part.modifier === 'optional') {
        result += '(?:' + prefix + '(' + value + ')' + suffix + ')' + mod;
        continue;
      }
      result += '(?:' + prefix + '((?:' + value + ')(?:' + suffix + prefix + '(?:' + value + '))*)' + suffix + ')';
      if (part.modifier === 'zero-or-more') result += '?';
    }
    return { source: result + '$', names };
  }

  function generatePatternString(parts, options) {
    let result = '';
    for (let i = 0; i < parts.length; i++) {
      const part = parts[i], prev = parts[i - 1] || null, next = parts[i + 1] || null;
      if (part.type === 'fixed-text') {
        if (part.modifier === 'none') result += escapePattern(part.value);
        else result += '{' + escapePattern(part.value) + '}' + modifierString(part.modifier);
        continue;
      }
      const customName = !/^[0-9]/.test(part.name);
      let grouping = part.suffix !== '' || (part.prefix !== '' && part.prefix !== options.prefix);
      if (!grouping && customName && part.type === 'segment-wildcard' && part.modifier === 'none' && next && next.prefix === '' && next.suffix === '') {
        if (next.type === 'fixed-text') grouping = next.value !== '' && validNameCodePoint(Array.from(next.value)[0], false);
        else grouping = /^[0-9]/.test(next.name);
      }
      if (!grouping && part.prefix === '' && prev && prev.type === 'fixed-text' && prev.value !== '' && Array.from(prev.value).pop() === options.prefix) grouping = true;
      if (grouping) result += '{';
      result += escapePattern(part.prefix);
      if (customName) result += ':' + part.name;
      if (part.type === 'regexp') result += '(' + part.value + ')';
      else if (part.type === 'segment-wildcard' && !customName) result += '(' + segmentWildcard(options) + ')';
      else if (part.type === 'full-wildcard') {
        if (!customName && (!prev || prev.type === 'fixed-text' || prev.modifier !== 'none' || grouping || part.prefix !== '')) result += '*';
        else result += '(' + FULL_WILDCARD + ')';
      }
      if (part.type === 'segment-wildcard' && customName && part.suffix !== '' && validNameCodePoint(Array.from(part.suffix)[0], false)) result += '\\';
      result += escapePattern(part.suffix);
      if (grouping) result += '}';
      result += modifierString(part.modifier);
    }
    return result;
  }

  function compileComponent(input, encode, options) {
    const parts = parsePattern(input, options, encode);
    const { source, names } = generateRegexp(parts, options);
    let regexp;
    try {
      regexp = new RegExpC(source, options.ignoreCase ? 'vi' : 'v');
    } catch (e) {
      throw typeError('Invalid regular expression in pattern');
    }
    return { pattern: generatePatternString(parts, options), regexp, names, hasRegExpGroups: parts.some((p) => p.type === 'regexp'), parts, encode, options };
  }

  const DEFAULT_OPTIONS = { delimiter: '', prefix: '', ignoreCase: false };
  const HOSTNAME_OPTIONS = { delimiter: '.', prefix: '', ignoreCase: false };
  const PATHNAME_OPTIONS = { delimiter: '/', prefix: '/', ignoreCase: false };

  // ------------------------------------------------------ canonicalization
  function canonicalizeProtocol(value) {
    if (value === '') return value;
    let url;
    try { url = new URLC(value + '://dummy.invalid/'); } catch (e) { throw typeError('Invalid protocol'); }
    return url.protocol.slice(0, -1);
  }
  function canonicalizeUsername(value) {
    if (value === '') return value;
    const url = new URLC('fake://fake-url');
    url.username = value;
    return url.username;
  }
  function canonicalizePassword(value) {
    if (value === '') return value;
    const url = new URLC('fake://fake-url');
    url.password = value;
    return url.password;
  }
  function canonicalizeHostname(value) {
    if (value === '') return value;
    const url = new URLC('https://dummy.invalid/');
    url.hostname = value;
    if (url.hostname === 'dummy.invalid' && value.replace(/[\t\n\r]/g, '').toLowerCase() !== 'dummy.invalid') throw typeError('Invalid hostname');
    return url.hostname;
  }
  function canonicalizeIPv6Hostname(value) {
    let result = '';
    for (const c of value) {
      if (!/^[0-9a-fA-F[\]:]$/.test(c)) throw typeError('Invalid IPv6 hostname');
      result += c.toLowerCase();
    }
    return result;
  }
  function canonicalizePort(value, protocol) {
    if (value === '') return value;
    const url = new URLC('fake://fake-url/');
    url.port = value;
    if (url.port === '') throw typeError('Invalid port');
    if (protocol !== undefined && SPECIAL[protocol] === url.port) return '';
    return url.port;
  }
  function canonicalizePathname(value) {
    if (value === '') return value;
    const leadingSlash = value[0] === '/';
    const url = new URLC('fake://fake-url/');
    url.pathname = (leadingSlash ? '' : '/-') + value;
    return leadingSlash ? url.pathname : url.pathname.substring(2);
  }
  function canonicalizeOpaquePathname(value) {
    if (value === '') return value;
    let url;
    // Sentinels keep the parser from stripping leading and trailing spaces
    // (the URL Standard runs the opaque path state with a state override).
    const wrap = !/[?#]/.test(value);
    try { url = new URLC(wrap ? 'data:x' + value + 'x' : 'data:' + value); } catch (e) { throw typeError('Invalid pathname'); }
    return wrap ? url.pathname.slice(1, -1) : url.pathname;
  }
  function canonicalizeSearch(value) {
    if (value === '') return value;
    const url = new URLC('fake://fake-url/');
    url.search = value;
    return url.search.substring(1);
  }
  function canonicalizeHash(value) {
    if (value === '') return value;
    const url = new URLC('fake://fake-url/');
    url.hash = value;
    return url.hash.substring(1);
  }

  // ------------------------------------------------ URLPatternInit processing
  const isAbsolutePathname = (input, type) => {
    if (input === '') return false;
    if (input[0] === '/') return true;
    if (type === 'url') return false;
    if (input.length < 2) return false;
    return (input[0] === '\\' || input[0] === '{') && input[1] === '/';
  };
  const processBase = (input, type) => type === 'pattern' ? escapePattern(input) : input;
  const isSpecial = (protocol) => Object.prototype.hasOwnProperty.call(SPECIAL, protocol);

  function processInit(init, type, defaults) {
    const result = defaults ? Object.assign({}, defaults) : {};
    const has = (k) => init[k] !== undefined;
    let base = null;
    if (has('baseURL')) {
      try { base = new URLC(init.baseURL); } catch (e) { throw typeError('Invalid baseURL'); }
      if (!has('protocol')) result.protocol = processBase(base.protocol.slice(0, -1), type);
      if (type !== 'pattern' && !has('protocol') && !has('hostname') && !has('port') && !has('username')) result.username = processBase(base.username, type);
      if (type !== 'pattern' && !has('protocol') && !has('hostname') && !has('port') && !has('username') && !has('password')) result.password = processBase(base.password, type);
      if (!has('protocol') && !has('hostname')) result.hostname = processBase(base.hostname, type);
      if (!has('protocol') && !has('hostname') && !has('port')) result.port = base.port;
      if (!has('protocol') && !has('hostname') && !has('port') && !has('pathname')) result.pathname = processBase(base.pathname, type);
      if (!has('protocol') && !has('hostname') && !has('port') && !has('pathname') && !has('search')) result.search = processBase(base.search.substring(1), type);
      if (!has('protocol') && !has('hostname') && !has('port') && !has('pathname') && !has('search') && !has('hash')) result.hash = processBase(base.hash.substring(1), type);
    }
    if (has('protocol')) {
      const stripped = init.protocol.endsWith(':') ? init.protocol.slice(0, -1) : init.protocol;
      result.protocol = type === 'pattern' ? stripped : canonicalizeProtocol(stripped);
    }
    if (has('username')) result.username = type === 'pattern' ? init.username : canonicalizeUsername(init.username);
    if (has('password')) result.password = type === 'pattern' ? init.password : canonicalizePassword(init.password);
    if (has('hostname')) result.hostname = type === 'pattern' ? init.hostname : canonicalizeHostname(init.hostname);
    if (has('port')) result.port = type === 'pattern' ? init.port : canonicalizePort(init.port, result.protocol);
    if (has('pathname')) {
      let pathname = init.pathname;
      const opaqueBase = base && !hasHierarchicalPath(base);
      if (base && !opaqueBase && !isAbsolutePathname(pathname, type)) {
        const basePath = processBase(base.pathname, type);
        const slash = basePath.lastIndexOf('/');
        if (slash >= 0) pathname = basePath.substring(0, slash + 1) + pathname;
      }
      if (type === 'pattern') result.pathname = pathname;
      else if (result.protocol === undefined || result.protocol === '' || isSpecial(result.protocol)) result.pathname = canonicalizePathname(pathname);
      else result.pathname = canonicalizeOpaquePathname(pathname);
    }
    if (has('search')) {
      const stripped = init.search.startsWith('?') ? init.search.substring(1) : init.search;
      result.search = type === 'pattern' ? stripped : canonicalizeSearch(stripped);
    }
    if (has('hash')) {
      const stripped = init.hash.startsWith('#') ? init.hash.substring(1) : init.hash;
      result.hash = type === 'pattern' ? stripped : canonicalizeHash(stripped);
    }
    return result;
  }

  // A URL has an opaque path when nothing follows its scheme's ':' but a
  // path that does not start with '/'.
  function hasHierarchicalPath(url) {
    return url.pathname.startsWith('/') || url.href.startsWith(url.protocol + '//');
  }

  // ------------------------------------------- constructor string parser
  function parseConstructorString(input) {
    const tokens = tokenize(input, false);
    const cps = Array.from(input);
    const result = {};
    let componentStart = 0, tokenIndex = 0, tokenIncrement = 1, groupDepth = 0, ipv6Depth = 0;
    let protocolSpecial = false, state = 'init';
    const safeToken = (i) => i < tokens.length ? tokens[i] : tokens[tokens.length - 1];
    const nonSpecialPatternChar = (i, value) => {
      const t = safeToken(i);
      return t.value === value && (t.type === 'char' || t.type === 'escaped-char' || t.type === 'invalid-char');
    };
    const isProtocolSuffix = () => nonSpecialPatternChar(tokenIndex, ':');
    const nextIsAuthoritySlashes = () => nonSpecialPatternChar(tokenIndex + 1, '/') && nonSpecialPatternChar(tokenIndex + 2, '/');
    const isIdentityTerminator = () => nonSpecialPatternChar(tokenIndex, '@');
    const isPasswordPrefix = () => nonSpecialPatternChar(tokenIndex, ':');
    const isPortPrefix = () => nonSpecialPatternChar(tokenIndex, ':');
    const isPathnameStart = () => nonSpecialPatternChar(tokenIndex, '/');
    const isSearchPrefix = () => {
      if (nonSpecialPatternChar(tokenIndex, '?')) return true;
      if (tokens[tokenIndex].value !== '?') return false;
      if (tokenIndex - 1 < 0) return true;
      const prev = safeToken(tokenIndex - 1);
      return !['name', 'regexp', 'close', 'asterisk'].includes(prev.type);
    };
    const isHashPrefix = () => nonSpecialPatternChar(tokenIndex, '#');
    const isGroupOpen = () => tokens[tokenIndex].type === 'open';
    const isGroupClose = () => tokens[tokenIndex].type === 'close';
    const isIPv6Open = () => nonSpecialPatternChar(tokenIndex, '[');
    const isIPv6Close = () => nonSpecialPatternChar(tokenIndex, ']');
    const componentString = () => {
      const token = tokens[tokenIndex];
      const start = safeToken(componentStart).index;
      return cps.slice(start, token.index).join('');
    };
    const rewind = () => { tokenIndex = componentStart; tokenIncrement = 0; };
    const rewindAndSet = (s) => { rewind(); state = s; };
    const changeState = (newState, skip) => {
      if (state !== 'init' && state !== 'authority' && state !== 'done') result[state] = componentString();
      if (state !== 'init' && newState !== 'done') {
        if (['protocol', 'authority', 'username', 'password'].includes(state) && ['port', 'pathname', 'search', 'hash'].includes(newState) && result.hostname === undefined) result.hostname = '';
        if (['protocol', 'authority', 'username', 'password', 'hostname', 'port'].includes(state) && ['search', 'hash'].includes(newState) && result.pathname === undefined) result.pathname = protocolSpecial ? '/' : '';
        if (['protocol', 'authority', 'username', 'password', 'hostname', 'port', 'pathname'].includes(state) && newState === 'hash' && result.search === undefined) result.search = '';
      }
      state = newState;
      tokenIndex += skip;
      componentStart = tokenIndex;
      tokenIncrement = 0;
    };
    const computeProtocolSpecial = () => {
      const component = compileComponent(componentString(), canonicalizeProtocol, DEFAULT_OPTIONS);
      protocolSpecial = matchesSpecialScheme(component);
    };
    while (tokenIndex < tokens.length) {
      tokenIncrement = 1;
      if (tokens[tokenIndex].type === 'end') {
        if (state === 'init') {
          rewind();
          if (isHashPrefix()) changeState('hash', 1);
          else if (isSearchPrefix()) changeState('search', 1);
          else changeState('pathname', 0);
          tokenIndex += tokenIncrement;
          continue;
        }
        if (state === 'authority') {
          rewindAndSet('hostname');
          tokenIndex += tokenIncrement;
          continue;
        }
        changeState('done', 0);
        break;
      }
      if (isGroupOpen()) { groupDepth++; tokenIndex += tokenIncrement; continue; }
      if (groupDepth > 0) {
        if (isGroupClose()) groupDepth--;
        else { tokenIndex += tokenIncrement; continue; }
      }
      switch (state) {
        case 'init':
          if (isProtocolSuffix()) rewindAndSet('protocol');
          break;
        case 'protocol':
          if (isProtocolSuffix()) {
            computeProtocolSpecial();
            let next = 'pathname', skip = 1;
            if (nextIsAuthoritySlashes()) { next = 'authority'; skip = 3; }
            else if (protocolSpecial) next = 'authority';
            changeState(next, skip);
          }
          break;
        case 'authority':
          if (isIdentityTerminator()) rewindAndSet('username');
          else if (isPathnameStart() || isSearchPrefix() || isHashPrefix()) rewindAndSet('hostname');
          break;
        case 'username':
          if (isPasswordPrefix()) changeState('password', 1);
          else if (isIdentityTerminator()) changeState('hostname', 1);
          break;
        case 'password':
          if (isIdentityTerminator()) changeState('hostname', 1);
          break;
        case 'hostname':
          if (isIPv6Open()) ipv6Depth++;
          else if (isIPv6Close()) ipv6Depth--;
          else if (isPortPrefix() && ipv6Depth === 0) changeState('port', 1);
          else if (isPathnameStart()) changeState('pathname', 0);
          else if (isSearchPrefix()) changeState('search', 1);
          else if (isHashPrefix()) changeState('hash', 1);
          break;
        case 'port':
          if (isPathnameStart()) changeState('pathname', 0);
          else if (isSearchPrefix()) changeState('search', 1);
          else if (isHashPrefix()) changeState('hash', 1);
          break;
        case 'pathname':
          if (isSearchPrefix()) changeState('search', 1);
          else if (isHashPrefix()) changeState('hash', 1);
          break;
        case 'search':
          if (isHashPrefix()) changeState('hash', 1);
          break;
      }
      tokenIndex += tokenIncrement;
    }
    if (result.hostname !== undefined && result.port === undefined) result.port = '';
    return result;
  }

  function matchesSpecialScheme(component) {
    for (const scheme of Object.keys(SPECIAL)) {
      if (component.regexp.exec(scheme) !== null) return true;
    }
    return false;
  }

  // ------------------------------------------------------------ URLPattern
  function toInit(value) {
    // WebIDL dictionary conversion: members in lexicographic order.
    if (value === undefined || value === null) return {};
    if (typeof value !== 'object' && typeof value !== 'function') throw typeError('URLPatternInit must be an object');
    const init = {};
    for (const key of ['baseURL', 'hash', 'hostname', 'password', 'pathname', 'port', 'protocol', 'search', 'username']) {
      const v = value[key];
      if (v !== undefined) init[key] = toUSV(v);
    }
    return init;
  }
  const isInitInput = (v) => v === undefined || v === null || typeof v === 'object' || typeof v === 'function';
  const isIPv6Pattern = (s) => {
    const c = Array.from(s);
    if (c.length < 2) return false;
    return c[0] === '[' || ((c[0] === '{' || c[0] === '\\') && c[1] === '[');
  };

  const P = Symbol('URLPattern');
  class URLPattern {
    constructor(input = undefined, baseURL = undefined, options = undefined) {
      if (arguments.length >= 2 && typeof baseURL !== 'string' && (baseURL === undefined || isInitInput(baseURL)) && options === undefined) {
        options = baseURL;
        baseURL = undefined;
      }
      let ignoreCase = false;
      if (options !== undefined && options !== null) {
        if (typeof options !== 'object' && typeof options !== 'function') throw typeError('Invalid URLPatternOptions');
        ignoreCase = !!options.ignoreCase;
      }
      let init;
      if (!isInitInput(input)) {
        init = parseConstructorString(toUSV(input));
        if (baseURL === undefined && init.protocol === undefined) throw typeError('A relative pattern needs a base URL');
        if (baseURL !== undefined) init.baseURL = toUSV(baseURL);
      } else {
        if (baseURL !== undefined) throw typeError('A base URL is only allowed with a string pattern');
        init = toInit(input);
      }
      const processed = processInit(init, 'pattern');
      for (const c of COMPONENTS) if (processed[c] === undefined) processed[c] = '*';
      if (isSpecial(processed.protocol) && processed.port === SPECIAL[processed.protocol]) processed.port = '';
      const caseOptions = (o) => Object.assign({}, o, { ignoreCase });
      const components = {};
      components.protocol = compileComponent(processed.protocol, canonicalizeProtocol, DEFAULT_OPTIONS);
      components.username = compileComponent(processed.username, canonicalizeUsername, DEFAULT_OPTIONS);
      components.password = compileComponent(processed.password, canonicalizePassword, DEFAULT_OPTIONS);
      components.hostname = isIPv6Pattern(processed.hostname)
        ? compileComponent(processed.hostname, canonicalizeIPv6Hostname, HOSTNAME_OPTIONS)
        : compileComponent(processed.hostname, canonicalizeHostname, HOSTNAME_OPTIONS);
      components.port = compileComponent(processed.port, (v) => canonicalizePort(v), DEFAULT_OPTIONS);
      components.pathname = matchesSpecialScheme(components.protocol)
        ? compileComponent(processed.pathname, canonicalizePathname, caseOptions(PATHNAME_OPTIONS))
        : compileComponent(processed.pathname, canonicalizeOpaquePathname, caseOptions(DEFAULT_OPTIONS));
      components.search = compileComponent(processed.search, canonicalizeSearch, caseOptions(DEFAULT_OPTIONS));
      components.hash = compileComponent(processed.hash, canonicalizeHash, caseOptions(DEFAULT_OPTIONS));
      defineProperty(this, P, { value: components });
    }

    test(input = undefined, baseURL = undefined) {
      return match(this, input, baseURL, arguments.length >= 2) !== null;
    }

    exec(input = undefined, baseURL = undefined) {
      return match(this, input, baseURL, arguments.length >= 2);
    }

    get hasRegExpGroups() {
      const c = components(this);
      return COMPONENTS.some((k) => c[k].hasRegExpGroups);
    }

    // Tentative (Chromium): the URL a component's pattern produces with
    // the given group values. Only fixed text and unmodified named segment
    // wildcards can be generated.
    generate(component, groups) {
      const c = components(this)[componentName(component)];
      if (groups === null || (typeof groups !== 'object' && typeof groups !== 'function')) throw typeError('Invalid groups');
      const values = Object.create(null);
      for (const key of Reflect.ownKeys(groups)) {
        if (typeof key !== 'string') continue;
        const desc = Reflect.getOwnPropertyDescriptor(groups, key);
        if (desc && desc.enumerable) values[toUSV(key)] = toUSV(groups[key]);
      }
      const segment = new RegExpC('^(?:' + segmentWildcard(c.options) + ')$', 'v');
      let result = '';
      for (const part of c.parts) {
        if (part.modifier !== 'none') throw typeError('Cannot generate a part with a modifier');
        if (part.type === 'fixed-text') { result += part.value; continue; }
        if (part.type !== 'segment-wildcard' || /^[0-9]/.test(part.name)) throw typeError('Cannot generate a wildcard or regular expression part');
        if (!(part.name in values)) throw typeError('Missing group ' + part.name);
        const value = c.encode(values[part.name]);
        if (!segment.test(value)) throw typeError('Group ' + part.name + ' does not match its segment');
        result += part.prefix + value + part.suffix;
      }
      return result;
    }

    // Tentative (Chromium): order two patterns' component by specificity.
    static compareComponent(component, left, right) {
      const name = componentName(component);
      const a = components(left)[name].parts, b = components(right)[name].parts;
      const n = Math.max(a.length, b.length);
      for (let i = 0; i < n; i++) {
        const r = comparePart(a[i] || EMPTY_PART, b[i] || EMPTY_PART);
        if (r) return r;
      }
      return 0;
    }
  }
  const EMPTY_PART = { type: 'fixed-text', value: '', modifier: 'none', prefix: '', suffix: '' };
  const TYPE_ORDER = { 'full-wildcard': 0, 'regexp': 1, 'segment-wildcard': 2, 'fixed-text': 3 };
  const MODIFIER_ORDER = { 'zero-or-more': 0, 'optional': 1, 'one-or-more': 2, 'none': 3 };
  const compareStrings = (x, y) => x < y ? -1 : x > y ? 1 : 0;
  function comparePart(x, y) {
    return Math.sign(TYPE_ORDER[x.type] - TYPE_ORDER[y.type]) || Math.sign(MODIFIER_ORDER[x.modifier] - MODIFIER_ORDER[y.modifier])
      || compareStrings(x.prefix, y.prefix) || compareStrings(x.value, y.value) || compareStrings(x.suffix, y.suffix);
  }
  function componentName(value) {
    const name = String(value);
    if (!COMPONENTS.includes(name)) throw typeError("The provided value '" + name + "' is not a valid enum value of type URLPatternComponent.");
    return name;
  }
  function components(pattern) {
    const c = pattern !== null && typeof pattern === 'object' ? pattern[P] : undefined;
    if (!c) throw typeError('Illegal invocation');
    return c;
  }
  for (const k of COMPONENTS) {
    defineProperty(URLPattern.prototype, k, {
      get: { [k]() { return components(this)[k].pattern; } }[k],
      enumerable: true, configurable: true,
    });
  }
  defineProperty(URLPattern.prototype, 'hasRegExpGroups', { enumerable: true });
  defineProperty(URLPattern.prototype, 'test', { enumerable: true });
  defineProperty(URLPattern.prototype, 'exec', { enumerable: true });
  defineProperty(URLPattern.prototype, 'generate', { enumerable: true });
  defineProperty(URLPattern, 'compareComponent', { enumerable: true });
  defineProperty(URLPattern.prototype, Symbol.toStringTag, { value: 'URLPattern', configurable: true });

  function match(pattern, input, baseURL, hasBase) {
    const c = components(pattern);
    const values = { protocol: '', username: '', password: '', hostname: '', port: '', pathname: '', search: '', hash: '' };
    const inputs = [];
    if (isInitInput(input)) {
      const init = toInit(input);
      if (hasBase && baseURL !== undefined) throw typeError('A base URL is only allowed with a string input');
      inputs.push(input === undefined ? {} : input);
      let applied;
      try { applied = processInit(init, 'url', values); } catch (e) { return null; }
      Object.assign(values, applied);
    } else {
      const s = toUSV(input);
      inputs.push(s);
      let base;
      if (baseURL !== undefined) {
        const b = toUSV(baseURL);
        try { base = new URLC(b); } catch (e) { return null; }
        inputs.push(b);
      }
      let url;
      try { url = base ? new URLC(s, base) : new URLC(s); } catch (e) { return null; }
      values.protocol = url.protocol.slice(0, -1);
      values.username = url.username;
      values.password = url.password;
      values.hostname = url.hostname;
      values.port = url.port;
      values.pathname = url.pathname;
      values.search = url.search.substring(1);
      values.hash = url.hash.substring(1);
    }
    const result = { inputs };
    for (const k of COMPONENTS) {
      const component = c[k];
      const m = component.regexp.exec(values[k]);
      if (m === null) return null;
      const groups = {};
      for (let i = 1; i <= component.names.length; i++) groups[component.names[i - 1]] = m[i];
      result[k] = { input: values[k], groups };
    }
    return result;
  }

  define('URLPattern', URLPattern);
})
