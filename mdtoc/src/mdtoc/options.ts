/**
 * src/mdtoc/options.ts
 */
import stripColor from "strip-color"
import diacritics from "diacritics-map"
import { RemarkablePlus } from "./remarkable"

export { getTitle, replaceDiacritics, slugify, defaultOptions }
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
  const inline: InlineToken[] | undefined =
    tokens ??
    (str.includes("[") || str.includes("<")
      ? new RemarkablePlus({}).parseInline(str)[0]?.children
      : undefined)
  if (!inline?.some((token) => token.type === "link_open")) return str
  return inline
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

  str = getTitle(str, tokens)
  str = stripColor(str)
  str = str.toLowerCase()

  // `.split()` is often (but not always) faster than `.replace()`
  str = str.split(" ").join("-")
  str = str.split(/\t/).join("--")
  if (options.stripHeadingTags !== false) {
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
