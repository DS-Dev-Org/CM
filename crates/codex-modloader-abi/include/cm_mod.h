#ifndef CM_MOD_H
#define CM_MOD_H

/* 由 cargo xtask gen 生成。 */

#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

#define ABI_MAJOR 1

#define ABI_MINOR 0

#define MAX_RESOURCES 64

#define MAX_RESOURCE_BYTES ((8 * 1024) * 1024)

#define MAX_CONTRIBUTION_NAME_BYTES 64

#define COLOR_DEFAULT UINT32_MAX

#define STYLE_BOLD 1

#define STYLE_ITALIC 2

#define STYLE_UNDERLINE 4

#define STYLE_REVERSE 8

#define CELL_WIDE 1

#define CELL_CONTINUATION 2

#define CURSOR_BLOCK 0

#define CURSOR_BAR 1

#define CURSOR_UNDERLINE 2

#define MOUSE_MOVE 0

#define MOUSE_PRESS 1

#define MOUSE_RELEASE 2

#define MOUSE_SCROLL 3

#define MOUSE_PRIMARY 1

#define MOUSE_MIDDLE 2

#define MOUSE_SECONDARY 3

#define MODIFIER_SHIFT 1

#define MODIFIER_CONTROL 2

#define MODIFIER_ALT 4

#define CLIPBOARD_GET 0

#define CLIPBOARD_SET 1

/**
 * 跨 FFI 传递原始 `u32`，接收端再用 `TryFrom` 检查。
 */
enum Status
#if defined(__cplusplus) || __STDC_VERSION__ >= 202311L
  : uint32_t
#endif // defined(__cplusplus) || __STDC_VERSION__ >= 202311L
 {
  Status_Ok = 0,
  Status_InvalidArgument = 1,
  Status_Unavailable = 2,
  Status_Failed = 3,
  Status_Cancelled = 4,
};
#ifndef __cplusplus
#if __STDC_VERSION__ >= 202311L
typedef enum Status Status;
#else
typedef uint32_t Status;
#endif // __STDC_VERSION__ >= 202311L
#endif // __cplusplus

enum Event
#if defined(__cplusplus) || __STDC_VERSION__ >= 202311L
  : uint32_t
#endif // defined(__cplusplus) || __STDC_VERSION__ >= 202311L
 {
  Event_Cancel = 4096,
  Event_Complete = 4097,
  Event_Service = 4098,
  Event_Canvas = 4099,
  Event_Mouse = 4100,
  Event_Paste = 4101,
  Event_Clipboard = 4102,
  Event_Load = 4103,
  Event_Unload = 4104,
};
#ifndef __cplusplus
#if __STDC_VERSION__ >= 202311L
typedef enum Event Event;
#else
typedef uint32_t Event;
#endif // __STDC_VERSION__ >= 202311L
#endif // __cplusplus

enum ContributionKind
#if defined(__cplusplus) || __STDC_VERSION__ >= 202311L
  : uint32_t
#endif // defined(__cplusplus) || __STDC_VERSION__ >= 202311L
 {
  ContributionKind_Service = 8192,
  ContributionKind_Canvas = 8193,
};
#ifndef __cplusplus
#if __STDC_VERSION__ >= 202311L
typedef enum ContributionKind ContributionKind;
#else
typedef uint32_t ContributionKind;
#endif // __STDC_VERSION__ >= 202311L
#endif // __cplusplus

typedef uint64_t RequestHandle;

/**
 * 借用的字节区间。空区间允许空指针。
 */
typedef struct Bytes {
  const uint8_t *data;
  size_t len;
} Bytes;

/**
 * 任意 worker 可调用。同一句柄只接受第一次完成，后续调用由宿主记录并忽略。
 */
typedef void (*CompleteFn)(void *context, RequestHandle handle, uint32_t status, struct Bytes data);

/**
 * 同一实例同一方向的句柄不复用。取消和完成事件沿用原请求的句柄。
 */
typedef struct Request {
  RequestHandle handle;
  uint32_t event;
  /**
   * 只在 `Complete` 事件里有意义。
   */
  uint32_t status;
  /**
   * 服务目标为 `<mod>/<service>`。其他事件可留空。
   */
  struct Bytes target;
  struct Bytes data;
} Request;

/**
 * 立即返回。需要跨调用使用的数据由接收方在返回前复制。
 */
typedef void (*DispatchFn)(void *context, const struct Request *request);

typedef struct CellStyle {
  /**
   * RGB 格式为 `0x00RRGGBB`。`COLOR_DEFAULT` 选择终端默认色。
   */
  uint32_t foreground;
  uint32_t background;
  uint32_t attributes;
} CellStyle;

typedef struct Cell {
  /**
   * 一个 UTF-8 字形。续格的字节区间为空。
   */
  struct Bytes glyph;
  struct CellStyle style;
  uint32_t flags;
  /**
   * 零表示没有超链接。
   */
  uint32_t hyperlink_id;
} Cell;

typedef struct Cursor {
  uint32_t column;
  uint32_t row;
  uint32_t shape;
  /**
   * 取值为 0 或 1。
   */
  uint32_t visible;
} Cursor;

typedef struct Hyperlink {
  uint32_t id;
  struct Bytes url;
} Hyperlink;

/**
 * 从 `first_row` 开始按行提交字符格。光标坐标相对于整个区域。
 */
typedef struct CanvasFrame {
  uint32_t columns;
  uint32_t first_row;
  uint32_t row_count;
  const struct Cell *cells;
  size_t cell_count;
  struct Cursor cursor;
  const struct Hyperlink *hyperlinks;
  size_t hyperlink_count;
} CanvasFrame;

typedef void (*PushFrameFn)(void *context, const struct CanvasFrame *frame);

typedef struct HostApi {
  uint32_t abi_major;
  uint32_t abi_minor;
  uint32_t struct_size;
  void *context;
  CompleteFn complete;
  /**
   * 提交异步服务或剪贴板请求。结果由 `Complete` 事件送回。
   */
  DispatchFn request;
  PushFrameFn push_frame;
} HostApi;

typedef struct Resource {
  struct Bytes name;
  struct Bytes data;
} Resource;

/**
 * 入口调用期间借用的初始化数据。状态目录使用本机路径编码。
 */
typedef struct Init {
  uint32_t struct_size;
  struct Bytes state_dir;
  struct Bytes config;
  const struct Resource *resources;
  size_t resource_count;
} Init;

typedef struct ModApi {
  uint32_t abi_major;
  uint32_t abi_minor;
  uint32_t struct_size;
  void *context;
  DispatchFn dispatch;
  DispatchFn on_load;
  DispatchFn on_unload;
} ModApi;

/**
 * `HostApi` 和 `ModApi` 的共同前缀。读取前缀之后仍须按字节检查各字段。
 */
typedef struct ApiHeader {
  uint32_t abi_major;
  uint32_t abi_minor;
  uint32_t struct_size;
} ApiHeader;

typedef struct CanvasSize {
  uint32_t columns;
  uint32_t rows;
} CanvasSize;

typedef struct MouseEvent {
  uint32_t column;
  uint32_t row;
  uint32_t kind;
  uint32_t button;
  uint32_t modifiers;
  int32_t scroll_x;
  int32_t scroll_y;
} MouseEvent;

typedef struct PasteEvent {
  struct Bytes text;
} PasteEvent;

typedef struct ClipboardEvent {
  uint32_t operation;
  struct Bytes data;
} ClipboardEvent;

typedef uint32_t (*ModEntry)(const struct HostApi *host,
                             const struct Init *init,
                             const struct ModApi **mod_api);

#ifdef __cplusplus
extern "C" {
#endif // __cplusplus

/**
 * mod 提供的唯一入口。成功时写入该实例存活期间有效的 API 表。
 */
extern uint32_t cm_mod_entry(const struct HostApi *host,
                             const struct Init *init,
                             const struct ModApi **mod_api);

#ifdef __cplusplus
}  // extern "C"
#endif  // __cplusplus

#endif  /* CM_MOD_H */
