#include <napi/native_api.h>

#include <cstdint>
#include <memory>
#include <string>

using RemoteCallback = void (*)(void *context, char *reply);
extern "C" void hghub_remote_submit(const uint8_t *input, size_t len, RemoteCallback callback, void *context);
extern "C" void hghub_remote_free(char *reply);
napi_value Transcribe(napi_env env, napi_callback_info info);
napi_value OpenSpeechModel(napi_env env, napi_callback_info info);
napi_value OpenSpeechStream(napi_env env, napi_callback_info info);

namespace {
constexpr size_t MaxRequestBytes = 96 * 1024;
// JSON can escape each byte of a 2 MiB proxy file as a six-byte sequence.
constexpr size_t MaxProxyImportBytes = MaxRequestBytes + 6 * 2 * 1024 * 1024;

struct Command {
    napi_deferred receiver{};
    napi_threadsafe_function tsfn{};
    std::unique_ptr<char, decltype(&hghub_remote_free)> reply{nullptr, hghub_remote_free};
};

void Complete(napi_env env, napi_value, void *, void *data) {
    std::unique_ptr<Command> command(static_cast<Command *>(data));
    if (!env) return;
    napi_value result;
    const char *text = command->reply ? command->reply.get() : R"({"ok":false,"error":{"code":"unavailable","message":"鸿蒙遥控请求失败。"}})";
    if (napi_create_string_utf8(env, text, NAPI_AUTO_LENGTH, &result) == napi_ok) {
        napi_resolve_deferred(env, command->receiver, result);
    } else {
        napi_value error;
        napi_create_string_utf8(env, "鸿蒙遥控响应编码失败。", NAPI_AUTO_LENGTH, &error);
        napi_reject_deferred(env, command->receiver, error);
    }
}

void OnReply(void *context, char *reply) {
    auto *command = static_cast<Command *>(context);
    command->reply.reset(reply);
    napi_threadsafe_function tsfn = command->tsfn;
    if (napi_call_threadsafe_function(tsfn, command, napi_tsfn_blocking) != napi_ok) {
        napi_release_threadsafe_function(tsfn, napi_tsfn_abort);
        delete command;
        return;
    }
    napi_release_threadsafe_function(tsfn, napi_tsfn_release);
}

template <size_t MaxBytes>
napi_value Execute(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value args[1];
    size_t size;
    if (napi_get_cb_info(env, info, &argc, args, nullptr, nullptr) != napi_ok || argc != 1 ||
        napi_get_value_string_utf8(env, args[0], nullptr, 0, &size) != napi_ok || size > MaxBytes) {
        napi_throw_type_error(env, nullptr, "鸿蒙遥控请求格式无效。");
        return nullptr;
    }
    std::string request(size, '\0');
    if (size > 0) {
        napi_get_value_string_utf8(env, args[0], request.data(), size + 1, nullptr);
    }

    auto command = std::make_unique<Command>();
    napi_value promise;
    napi_value name;
    if (napi_create_promise(env, &command->receiver, &promise) != napi_ok ||
        napi_create_string_utf8(env, "HGhubRemote", NAPI_AUTO_LENGTH, &name) != napi_ok ||
        napi_create_threadsafe_function(
            env, nullptr, nullptr, name, 0, 1, nullptr, nullptr, nullptr, Complete, &command->tsfn) != napi_ok) {
        napi_throw_error(env, nullptr, "无法安排鸿蒙遥控请求。");
        return nullptr;
    }
    Command *raw = command.release();
    hghub_remote_submit(reinterpret_cast<const uint8_t *>(request.data()), request.size(), OnReply, raw);
    return promise;
}

napi_value Init(napi_env env, napi_value exports) {
    napi_property_descriptor properties[] = {
        {"execute", nullptr, Execute<MaxRequestBytes>, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"prepareProxyImport", nullptr, Execute<MaxProxyImportBytes>, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"openSpeechModel", nullptr, OpenSpeechModel, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"openSpeechStream", nullptr, OpenSpeechStream, nullptr, nullptr, nullptr, napi_default, nullptr},
        {"transcribe", nullptr, Transcribe, nullptr, nullptr, nullptr, napi_default, nullptr},
    };
    napi_define_properties(env, exports, sizeof(properties) / sizeof(properties[0]), properties);
    return exports;
}

napi_module module = {1, 0, nullptr, Init, "hghub_remote", nullptr, {nullptr}};
} // namespace

extern "C" __attribute__((constructor)) void RegisterHGhubRemote() {
    napi_module_register(&module);
}
