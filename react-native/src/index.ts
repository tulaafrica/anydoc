/**
 * react-native-anydoc: any office document -> DocumentIR, natively, off the
 * JS thread.
 *
 * The result shape and the never-rejects-for-document-reasons promise are
 * the package's public contract (see README) - a caller can route documents
 * by format across multiple converters without knowing which one produced
 * the IR.
 */

import { NitroModules } from 'react-native-nitro-modules'
import type { DocumentConverter, NativeConvertOutput } from './specs/DocumentConverter.nitro'

/** One extracted asset (image bytes referenced by the IR's assetRefs). */
export interface ConvertedAsset {
  assetRef: string
  contentType: string | null
  bytes: ArrayBuffer
}

export type ConvertResult =
  | {
      status: 'ok'
      /** DocumentIR v2 - identical shape to rn-docx-ir's output. */
      ir: unknown
      assets: ConvertedAsset[]
      warnings: string[]
    }
  | { status: 'fallback'; reason: string; detail: string }

let converter: DocumentConverter | null = null

function getConverter(): DocumentConverter {
  if (converter == null) {
    converter = NitroModules.createHybridObject<DocumentConverter>('DocumentConverter')
  }
  return converter
}

/**
 * Convert document bytes to DocumentIR.
 *
 * NEVER rejects for document reasons - corrupt, encrypted, unsupported and
 * hostile inputs all resolve to `{status: 'fallback'}` (the Rust side maps
 * even its own panics to that). A rejection here means the native module
 * itself is broken, and the caller should fall back to the JS converter.
 */
export async function convertDocumentToIr(
  bytes: ArrayBuffer | Uint8Array,
  options?: ConvertOptions,
): Promise<ConvertResult> {
  const input =
    bytes instanceof Uint8Array
      ? bytes.byteLength === bytes.buffer.byteLength && bytes.byteOffset === 0
        ? (bytes.buffer as ArrayBuffer)
        : bytes.slice().buffer
      : bytes

  const extension = extensionOf(options?.fileName)
  const output = extension
    ? await getConverter().convertAs(input, extension)
    : await getConverter().convert(input)
  return parseResult(output)
}

export interface ConvertOptions {
  /**
   * The file's name (or just its extension). Only consulted for formats
   * with no content signature - CSV - which cannot be recognised from the
   * bytes alone. Every other format is still detected from its content, so
   * a misnamed file converts as what it really is.
   */
  fileName?: string
}

function extensionOf(fileName: string | undefined): string | null {
  if (!fileName) return null
  const dot = fileName.lastIndexOf('.')
  const ext = dot >= 0 ? fileName.slice(dot + 1) : fileName
  return ext.length > 0 && ext.length <= 8 ? ext : null
}

/**
 * The native layer already split the Rust buffer: the result JSON arrives as
 * a string (UTF-8 -> UTF-16 done in C++), and `assets` is the raw trailing
 * blob with each asset's offset/length declared in the JSON.
 */
function parseResult(output: NativeConvertOutput): ConvertResult {
  const parsed = JSON.parse(output.json)

  if (parsed.status !== 'ok') {
    return {
      status: 'fallback',
      reason: parsed.reason ?? 'parse-error',
      detail: parsed.detail ?? '',
    }
  }

  const blob = output.assets
  const assets: ConvertedAsset[] = (parsed.assets ?? []).map(
    (asset: { assetRef: string; contentType?: string; offset: number; length: number }) => ({
      assetRef: asset.assetRef,
      contentType: asset.contentType ?? null,
      bytes: blob.slice(asset.offset, asset.offset + asset.length),
    }),
  )

  return { status: 'ok', ir: parsed.ir, assets, warnings: [] }
}

export type { DocumentConverter }
