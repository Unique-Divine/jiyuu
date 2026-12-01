/**
 * src/mdtoc/generate.ts
 *
 * markdown-toc <https://github.com/Unique-Divine/jiyuu/mdtoc>
 *
 * Forked from legacy code:
 * - markdown-toc <https://github.com/jonschlinkert/markdown-toc>
 *
 * Released under the MIT License.
 */

import * as querystring from "querystring" // NOTE querystring API is deprecated
import markdownLink from "markdown-link"
import listitem from "list-item"
import type { Remarkable } from "remarkable"
import { RemarkablePlus } from "./remarkable"
import {
  slugify,
  type SlugifyOptions,
  type InlineToken,
  getLinkedTitle,
} from "./options"
import { insert } from "./insert"

export { insert }

export { slugify }

export interface GenerateOptions extends SlugifyOptions {
  firsth1?: boolean
  maxdepth?: number
  linkify?: boolean | LinkifyFn
  num?: number
  strip?: boolean | string[] | StripFn
  titleize?: boolean | TitleizeFn
  // Add other possible options here...
  hLevel?: number
  bullets?: string | string[]
  chars?: string | string[]

  /**
   * filter (`FilterFn`): returns truthy to include the item, falsy to exclude it.
   * The return value is checked for truthiness, not used as a replacement.
   * */
  filter?: FilterFn
  append?: string
  highest?: number
}

type LinkifyFn = (
  tok: Token,
  text: string,
  slug: string,
  options: GenerateOptions,
) => string

type StripFn = (str: string, opts?: GenerateOptions) => string

type TitleizeFn = (str: string, options?: GenerateOptions) => string

/**
 * FilterFn: returns truthy to include the item, falsy to exclude it.
 * The return value is checked for truthiness, not used as a replacement.
 * */
export type FilterFn = (content: string, ele: Token, arr: Token[]) => string

export interface Token {
  content: string
  type?: string
  lvl: number
  hLevel: number
  i?: number
  seen?: number
  slug?: string
  children?: Token[]
  lines: number[]
}

export interface JsonToken {
  content: string
  slug: string
  lvl: number
  i?: number
  seen: number
}

export function generate(options?: GenerateOptions): any {
  const opts = { ...{ firsth1: true, maxdepth: 6 }, ...options }
  const stripFirst = opts.firsth1 === false
  if (opts.linkify === undefined) opts.linkify = true

  return function (md: RemarkablePlus) {
    md.renderer.render = function (
      tokens: Token[],
      _options: unknown,
      env: Remarkable.Env,
    ) {
      const copiedTokens = [...tokens]
      const seen = new Map<string, number>()
      const slugOptions = { ...opts, num: 0 }
      let htmlParser: RemarkablePlus | undefined
      let tocstart = -1
      const arr: Token[] = []
      const res: {
        json?: JsonToken[]
        highest?: number
        tokens?: Token[]
        content?: string
      } = {}

      for (let i = 0; i < copiedTokens.length; i++) {
        const token = copiedTokens[i]
        if (/<!--[ \t]*toc[ \t]*-->/.test(token.content)) {
          tocstart = token.lines[1]
        }

        if (token.type === "heading_open") {
          copiedTokens[i + 1].lvl = copiedTokens[i].hLevel
          copiedTokens[i + 1].i = i
          arr.push(copiedTokens[i + 1])
        }
      }

      let result: Token[] = []
      res.json = []

      for (const tok of arr) {
        if (!tok.content) continue
        let inline: InlineToken[] | undefined = tok.children
        if (
          !md.options.html &&
          tok.content.includes("<") &&
          inline?.some((token) => token.type === "link_open")
        ) {
          // Only real HTML tags should be discarded from a linked title.
          htmlParser ??= new RemarkablePlus({ options: { html: true } })
          inline =
            htmlParser.parseInline(tok.content, env)[0]?.children ?? inline
        }
        const base = slugify(tok.content, slugOptions, inline)
        let suffix = seen.get(base) ?? 0
        let slug = base
        while (seen.has(slug)) {
          suffix += 1
          slug = `${base}-${suffix}`
          if (typeof opts.slugify === "function") {
            const custom = slugify(
              tok.content,
              { ...slugOptions, num: suffix },
              inline,
            )
            if (!seen.has(custom)) slug = custom
          }
        }
        seen.set(base, suffix)
        seen.set(slug, 0)

        if (!tok.lines || tok.lines[0] <= tocstart) continue
        tok.seen = suffix
        tok.slug = slug
        res.json.push({
          content: tok.content,
          slug,
          lvl: tok.lvl,
          i: tok.i,
          seen: suffix,
        })
        result.push(opts.linkify ? linkify(tok, opts, inline) : tok)
      }

      if (stripFirst && result.length > 0 && result[0].lvl === 1) {
        result = result.slice(1)
        res.json = res.json.slice(1)
      }
      opts.highest = highest(result)
      res.highest = opts.highest
      res.tokens = copiedTokens

      const { out, bList: _bList } = bullets(result, opts)
      res.content = out
      if (opts.append) res.content += opts.append
      return res
    }
  }
}

/** ListItemFn: Func that creates a single markdown list item for the Toc. */
type ListItemFn = (level: number, content: string) => string

const isListItemFn = (fn: any): fn is ListItemFn => {
  if (typeof fn !== "function") {
    return false // wrong type of object
  } else if (fn.length !== 2) {
    return false // wrong number of args
  }

  try {
    const tempResult = fn(1, "test")
    return typeof tempResult === "string"
  } catch (_error) {
    // If calling the func throws an error, it's not a ListItemFn
    return false
  }
}

const newListitemFn = (
  opts: GenerateOptions,
  fn: FilterFn | null,
): ListItemFn => {
  const liFn = listitem(opts, fn as Function)
  if (isListItemFn(liFn)) return liFn
  throw Error(`list item fn has the wrong type ${JSON.stringify(liFn)}`)
}

/**
 * Render markdown list bullets
 *
 * @param  {Array} `arr` Array of Toc `Token` items
 * @param  {GenerateOptions} `options`
 * @return  {Object} `{ out: string; bList: BulletList }`, where
 *   - `out` is the Toc output string with bullets
 *   - `bList`: Structured object version of `out`. Great for debugging.
 */
export function bullets(
  arr: Token[],
  options?: GenerateOptions,
): { out: string; bList: BulletList } {
  const opts = {
    indent: "  ",
    ...options,
  }

  opts.chars = opts.chars || opts.bullets || ["-", "*", "+"]

  const fn = typeof opts.filter === "function" ? opts.filter : null
  const li: ListItemFn = newListitemFn(opts, fn)

  const includeFirstH1 = opts.firsth1 === true
  return new BulletsParser(arr).bullets(includeFirstH1, fn, li, opts)
}

interface IBulletState {
  firstIsH1: null | boolean
  numH1s: number
  noTokens: boolean
  soloToken: boolean
  tokens: Token[]
}

type BulletList = { bullet: string; lvl: number; content: string }[]

export class BulletsParser implements IBulletState {
  firstIsH1: null | boolean
  numH1s: number
  noTokens: boolean
  soloToken: boolean
  tokens: Token[]
  hs: { lvl: number; content: string }[]

  constructor(tokens: Token[]) {
    this.noTokens = tokens.length === 0
    this.soloToken = tokens.length === 1
    this.firstIsH1 = null
    this.numH1s = 0
    this.tokens = tokens
    this.hs = []
    if (tokens.length < 2) return
    this.parseTokens()
  }

  parseTokens = (): void => {
    // TODO: Useful debug for feature development
    // console.debug("DEBUG parseTokens: %o", this.tokens)
    this.tokens.forEach((token, idx) => {
      const isH1 = token.lvl === 1
      if (isH1) this.numH1s += 1
      if (idx === 0) {
        this.firstIsH1 = isH1
      }
    })
  }

  otherH1sPresent = (): boolean => {
    if (this.numH1s === 0) return false
    else if (this.firstIsH1 && this.numH1s > 1) return true
    else if (!this.firstIsH1 && this.numH1s > 0) return true
    return false
  }

  bulletList = (
    includeFirstH1: boolean,
    fn: FilterFn | null,
    li: ListItemFn,
    opts: GenerateOptions,
  ): BulletList => {
    // TODO: Useful debug for feature development
    // const indent: boolean = this.indent(includeFirstH1)
    const unindent: number = !this.indent(includeFirstH1) ? 1 : 0
    // console.debug("DEBUG obj: %o", { includeFirstH1, unindent, indent })
    const bList: BulletList = []
    this.tokens.forEach((ele) => {
      ele.lvl -= unindent

      if (fn && !fn(ele.content, ele, this.tokens)) {
        return
      }

      const maxDepth = opts.maxdepth ?? 3
      // console.debug("DEBUG obj: %o", { opts, maxDepth, tokens: this.tokens })
      if (ele.lvl > maxDepth) {
        return
      }

      // generate() sets highest before rendering the bullet list.
      const lvl = ele.lvl - opts.highest!
      const { content } = ele
      bList.push({ bullet: li(lvl, content), lvl, content })
    })
    return bList
  }

  bullets = (
    includeFirstH1: boolean,
    fn: FilterFn | null,
    li: ListItemFn,
    opts: GenerateOptions,
  ): { out: string; bList: BulletList } => {
    const bList = this.bulletList(includeFirstH1, fn, li, opts)
    return {
      out: bList.map((item) => item.bullet).join("\n"),
      bList,
    }
  }

  // assume arr.length >=  2   -> 2 headings
  //
  // case: h1, h2, ..., h1, ... -> indent
  // "first is h1" AND "other h1s present"
  //
  // case: h2, h2, ... -> unindent
  // NOT "first is h1" AND NOT "other h1s present"
  //
  // case: h1, h2, ... -> if includeFirstH1 ? indent : unindent
  // "first is h1" AND NOT "other h1s present"
  //
  // case: h2, ..., h1, ...  -> indent
  // NOT "first is h1" AND "other h1s present"
  //
  // case: arr.length = 0   -> error
  // case: arr.length = 1   -> unindent
  indent = (includeFirstH1: boolean): boolean => {
    const { firstIsH1 } = this
    const otherH1sPresent = this.otherH1sPresent()

    // TODO: Useful debug for feature development
    // console.debug("DEBUG obj: %o", { otherH1sPresent, firstIsH1 })

    if (firstIsH1 && otherH1sPresent) return true
    else if (firstIsH1 && !otherH1sPresent) return includeFirstH1 ? true : false
    else if (!firstIsH1 && otherH1sPresent) return true
    else if (!firstIsH1 && !otherH1sPresent) return true
    else return false
    // if (this.soloToken) return false
    // if (this.noTokens) return false
  }
}

/**
 * Get the highest heading level in the array, so we can un-indent the proper
 * number of levels. For example, a document with an "h1" heading has highest=1.
 * If the topmost heading is an h2, then highest is 2.
 *
 * @param {Array} `arr` Array of tokens
 * @return {Number} Highest level
 */
export function highest(arr: Token[]): number {
  const sorted = arr.slice().sort((a, b) => a.lvl - b.lvl)

  return sorted.length ? sorted[0].lvl : 0
}

/**
 * Turn headings into anchors
 */
export function linkify(
  tok: Token,
  options?: GenerateOptions,
  tokens?: InlineToken[],
): Token {
  const opts = { ...options }
  if (tok && tok.content) {
    opts.num = tok.seen
    const inline = tokens ?? tok.children
    const text = titleize(tok.content, opts, inline)
    const slug = tok.slug ?? slugify(tok.content, opts, inline)
    const escapedSlug = querystring.escape(slug)

    // console.debug("DEBUG linkfiy: %o", { escapedSlug, opts, tok, text, slug, })
    let linkifyFunc: LinkifyFn = (_tok, text, escapedSlug, _opts) =>
      markdownLink(text, `#${escapedSlug}`)
    if (opts && typeof opts.linkify === "function") {
      linkifyFunc = opts.linkify
    }
    tok.content = linkifyFunc(tok, text, escapedSlug, opts)
  }
  return tok
}
/**
 * Titleize the title part of a markdown link.
 */
export function titleize(
  str: string,
  opts?: GenerateOptions,
  tokens?: InlineToken[],
): string {
  if (opts && opts.strip) {
    return strip(str, opts)
  }

  if (opts && opts.titleize === false) return str

  if (opts && typeof opts.titleize === "function") {
    return opts.titleize(str, opts)
  }

  const linkedTitle = getLinkedTitle(str, tokens)
  const text = (linkedTitle ?? str.replace(/<\/?[^>]+>/g, ""))
    .replace(/[ \t]+/g, " ")
    .trim()
  return linkedTitle === undefined
    ? text
    : text
        .replace(/[\\[\]*_~\x60]/g, "\\$&")
        .replaceAll("&", "&amp;")
        .replaceAll("<", "&lt;")
        .replaceAll(">", "&gt;")
}

/**
 * Optionally strip specified words from heading text (not url)
 */
export function strip(str: string, opts?: GenerateOptions): string {
  if (!opts) return str
  if (!opts.strip) return str

  if (typeof opts.strip === "function") {
    return opts.strip(str, opts)
  }

  if (Array.isArray(opts.strip) && opts.strip.length) {
    const res = opts.strip.join("|")
    const re = new RegExp(res, "g")
    str = str.trim().replace(re, "")
    return str.replace(/^-|-$/g, "")
  }

  return str
}
