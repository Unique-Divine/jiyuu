#ifndef CBM_SOURCE_TEXT_H
#define CBM_SOURCE_TEXT_H

#include <stddef.h>

/* The class of a block that malloc gave. */
enum { CBM_SOURCE_MALLOC = -1 };

/* Every reader of source text passes what it read through this function, so
 * that positions from the parser fit in each of them. Valid UTF-8 stays in the
 * same block. In other text, each byte that is not UTF-8 is read as
 * Windows-1252, in a new block of the same class with `padding` zero bytes
 * after it. A binary file comes back in the same block with the length 0. NULL
 * if memory runs out; the block is released then.
 * See source_text.rs. */
char *cbm_source_text(int mem_class, char *block, size_t *length, size_t padding);

#endif
