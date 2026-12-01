/**
 * src/mdtoc/options.ts
 */
import stripColor from "strip-color"
import diacritics from "diacritics-map"
import { RemarkablePlus } from "./remarkable"

export { getLinkedTitle, getTitle, replaceDiacritics, slugify, defaultOptions }
export interface SlugifyOptions {
  slugify?: SlugifyFn | boolean
  stripHeadingTags?: boolean
  num?: number
}

export type SlugifyFn = (str: string, options: SlugifyOptions) => string

export interface InlineToken {
  type?: string
  content?: string
  alt?: string
}

/**
 * Use the visible inline text when a heading contains links.
 */
function getTitle(str: string, tokens?: InlineToken[]): string {
  return getLinkedTitle(str, tokens) ?? str
}

function getLinkedTitle(
  str: string,
  tokens?: InlineToken[],
  stripTags = true,
): string | undefined {
  const inline: InlineToken[] | undefined =
    tokens ??
    (str.includes("[") || str.includes("<")
      ? new RemarkablePlus({ options: { html: true } }).parseInline(str)[0]
          ?.children
      : undefined)
  if (!inline?.some((token) => token.type === "link_open")) return undefined
  return inline
    .filter((token) => !stripTags || token.type !== "htmltag")
    .map((token) =>
      token.type === "softbreak" || token.type === "hardbreak"
        ? " "
        : (token.content ?? token.alt ?? ""),
    )
    .join("")
}

const defaultOptions: SlugifyOptions = {
  slugify: (str: string, _options: SlugifyOptions) => str,
  stripHeadingTags: false,
  num: undefined,
}

/**
 * Slugify the url part of a markdown link.
 *
 * @name  options.slugify
 * @param  {String} `str` The string to slugify
 * @param  {Object} `options` Pass a custom slugify function on `options.slugify`
 * @return {String}
 * @api public
 */
function slugify(
  str: string,
  options?: SlugifyOptions,
  tokens?: InlineToken[],
): string {
  if (!options) options = defaultOptions

  if (options.slugify === false) return str
  if (typeof options.slugify === "function") {
    return options.slugify(str, options)
  }

  const stripTags = options.stripHeadingTags !== false
  const linkedTitle = getLinkedTitle(str, tokens, stripTags)
  str = stripColor(linkedTitle ?? str)
  str = str.toLowerCase()

  // `.split()` is often (but not always) faster than `.replace()`
  str = str.split(" ").join("-")
  str = str.split(/\t/).join("--")
  if (linkedTitle === undefined && stripTags) {
    str = str.split(/<\/?[^>]+>/).join("")
  }
  str = str.split(/[|$&`~=\\\/@+*!?({[\]})<>=.,;:'"^#%]/).join("")
  str = str
    .split(/[。？！，、；：“”【】（）〔〕［］﹃﹄“ ”‘’﹁﹂—…－～《》〈〉「」]/)
    .join("")
  str = replaceDiacritics(str)
  if (options.num) {
    str += `-${options.num}`
  }
  return str
}

function replaceDiacritics(str: string) {
  return str.replace(/[À-ž]/g, (ch) => diacritics[ch] || ch)
}
